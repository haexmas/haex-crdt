//! Renamed columns of a synced table (spec 007). Part of [`super`].
//!
//! Every synced row keeps, per column, the HLC of its last write and a
//! signature over table, row, column, HLC and value, both keyed by the
//! column's name. `ALTER TABLE … RENAME COLUMN` renames the column but not
//! these keys, so the scanner would never list the column again and the
//! signature would cover a name that no longer exists. [`move_renamed_columns`]
//! moves both to the new name in the same transaction and signs the value
//! again under it. The HLC stays: a rename moves a value, it does not write
//! it, so a store that ran the same rename holds the same value with the
//! same HLC and nothing is sent because of it (research R1).

use rusqlite::Transaction;
use sqlparser::ast::{AlterTableOperation, Statement};

use super::{baseline_added_columns, crdt_table, main_table, trigger_gate};
use crate::crdt::apply::toggle_triggers;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, SIGN_FUNCTION_NAME};
use crate::crdt::trigger::{
    get_table_schema, has_misplaced_triggers, has_no_crdt_triggers, is_safe_identifier,
    setup_triggers_for_table,
};
use crate::db::core::parse_sql_statements;
use crate::db::core::parsing::bare_words;
use crate::db::error::DatabaseError;
use crate::error::Result;

const NO_SYNC: &str = "_no_sync";

/// One column rename in a synced table: the table's stored name, the old
/// column's stored name (read before the rename ran) and the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnRename {
    pub table: String,
    pub old: String,
    pub new: String,
}

/// The column renames of `operations`, in statement order.
pub(crate) fn renamed_columns(operations: &[AlterTableOperation]) -> Vec<(String, String)> {
    operations
        .iter()
        .filter_map(|operation| match operation {
            AlterTableOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => Some((old_column_name.value.clone(), new_column_name.value.clone())),
            _ => None,
        })
        .collect()
}

/// Replaces each rename's old name, as the statement spelled it, by the
/// column's stored name, before the rename runs. Whether a column ships is
/// decided on its stored name (`_no_sync`, case-sensitive, like the
/// triggers and the scanner), and SQLite matches the statement's name
/// without regard to case.
pub(crate) fn resolve_stored_names(
    tx: &Transaction,
    table: &str,
    renames: &mut [(String, String)],
) -> Result<()> {
    if renames.is_empty() {
        return Ok(());
    }
    let Some(actual) = crdt_table(tx, table)? else {
        return Ok(());
    };
    let columns = get_table_schema(tx, &actual).map_err(DatabaseError::from)?;
    for (old, _) in renames.iter_mut() {
        if let Some(column) = columns.iter().find(|c| c.name.eq_ignore_ascii_case(old)) {
            old.clone_from(&column.name);
        }
    }
    Ok(())
}

/// Before `sql` runs in a consumer migration: the column renames it will
/// make in synced tables, with the stored names of table and old column.
/// A statement that renames a column but that sqlparser cannot read is
/// refused: its values would stay under the old name unnoticed.
pub(crate) fn renames_in(tx: &Transaction, sql: &str) -> Result<Vec<ColumnRename>> {
    let statements = match parse_sql_statements(sql) {
        Ok(statements) => statements,
        Err(_) if renames_a_column(sql) => {
            return Err(DatabaseError::UnsupportedStatement {
                reason: "a migration that renames a column must be one the crate can read, so \
                         the column's values move to its new name"
                    .to_string(),
                sql: sql.to_string(),
            }
            .into());
        }
        Err(_) => return Ok(Vec::new()),
    };
    let mut renames = Vec::new();
    for statement in &statements {
        let Statement::AlterTable(alter) = statement else {
            continue;
        };
        let Some(table) = main_table(&alter.name) else {
            continue;
        };
        let Some(actual) = crdt_table(tx, &table)? else {
            continue;
        };
        let mut pairs = renamed_columns(&alter.operations);
        resolve_stored_names(tx, &actual, &mut pairs)?;
        renames.extend(pairs.into_iter().map(|(old, new)| ColumnRename {
            table: actual.clone(),
            old,
            new,
        }));
    }
    Ok(renames)
}

/// Whether a statement sqlparser cannot read may rename a column. One that
/// does not even tokenize (an unterminated comment, which SQLite accepts)
/// counts when its text holds `ALTER` and `RENAME` anywhere.
fn renames_a_column(sql: &str) -> bool {
    match bare_words(sql) {
        Some(words) => {
            words.first().is_some_and(|w| w == "ALTER")
                && words
                    .windows(2)
                    .any(|pair| pair[0] == "RENAME" && pair[1] == "COLUMN")
        }
        None => {
            let upper = sql.to_ascii_uppercase();
            upper.contains("ALTER") && upper.contains("RENAME")
        }
    }
}

/// After the statement of [`renames_in`] ran: moves the records of each
/// rename (see [`move_renamed_columns`]) and sets the table's triggers up
/// again at once, when it has its own, so a later statement of the same
/// migration stamps the column under its new name. A table that still
/// carries the triggers of an earlier name keeps them: they tell the
/// migration's end that it was renamed, which signs it again as a whole.
pub(crate) fn complete_renames(tx: &Transaction, renames: &[ColumnRename]) -> Result<()> {
    for rename in renames {
        let pair = [(rename.old.clone(), rename.new.clone())];
        move_renamed_columns(tx, &rename.table, &pair)?;
        let own_triggers = !has_no_crdt_triggers(tx, &rename.table).map_err(DatabaseError::from)?
            && !has_misplaced_triggers(tx, &rename.table).map_err(DatabaseError::from)?;
        if own_triggers {
            setup_triggers_for_table(tx, &rename.table, true).map_err(DatabaseError::from)?;
        }
    }
    Ok(())
}

/// Moves the HLC and the signature of every row of `table` from each
/// rename's old column name (its stored name, see [`resolve_stored_names`])
/// to its new one and signs the value again under the new name with the
/// unchanged HLC. Rows without an entry under the old name are left as they
/// are. A column renamed to a `_no_sync` name loses its records, since it
/// never ships again; one renamed from such a name gets the baseline of an
/// added column, since it never had any. Runs right after the rename
/// statement, with the triggers switched off, so the move itself stamps
/// nothing. A new name the triggers could not use is refused here already.
pub(crate) fn move_renamed_columns(
    tx: &Transaction,
    table: &str,
    renames: &[(String, String)],
) -> Result<()> {
    if renames.is_empty() {
        return Ok(());
    }
    if let Some((_, new)) = renames.iter().find(|(_, new)| !is_safe_identifier(new)) {
        return Err(DatabaseError::UnsupportedStatement {
            reason: format!(
                "a column of the synced table '{table}' cannot be named '{new}': a synced \
                 column's name holds letters, digits, '_' and '-' only"
            ),
            sql: format!("ALTER TABLE {table} RENAME COLUMN … TO {new}"),
        }
        .into());
    }
    let previous = trigger_gate(tx)?;
    toggle_triggers(tx, "0")?;
    let moved = renames.iter().try_for_each(|(old, new)| {
        match (old.ends_with(NO_SYNC), new.ends_with(NO_SYNC)) {
            (_, true) => drop_records(tx, table, old),
            (true, false) => baseline_added_columns(tx, table, std::slice::from_ref(new)),
            (false, false) => move_one(tx, table, old, new),
        }
    });
    // The move's own error comes first; the gate is restored either way.
    let restored = toggle_triggers(tx, &previous);
    moved.and(restored)
}

/// The key `?1` has in a row of `table`'s HLC map, as the trigger stored it:
/// SQLite matches column names without regard to case, and so does the
/// statement that renamed it.
fn stored_key(table: &str) -> String {
    format!(
        "(SELECT j.key FROM json_each(\"{table}\".{COLUMN_HLCS_COLUMN}) j \
         WHERE j.key = ?1 COLLATE NOCASE LIMIT 1)"
    )
}

fn drop_records(tx: &Transaction, table: &str, old: &str) -> Result<()> {
    let key = stored_key(table);
    let path = format!("'$.\"' || {key} || '\"'");
    tx.execute(
        &format!(
            "UPDATE \"{table}\" SET \
             {COLUMN_HLCS_COLUMN} = json_remove({COLUMN_HLCS_COLUMN}, {path}), \
             {COLUMN_SIGS_COLUMN} = json_remove({COLUMN_SIGS_COLUMN}, {path}) \
             WHERE {key} IS NOT NULL"
        ),
        [old],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}

fn move_one(tx: &Transaction, table: &str, old: &str, new: &str) -> Result<()> {
    let pk_args: String = get_table_schema(tx, table)
        .map_err(DatabaseError::from)?
        .into_iter()
        .filter(|c| c.is_pk)
        .map(|c| format!(", '{}', \"{}\"", c.name.replace('\'', "''"), c.name))
        .collect();
    let key = stored_key(table);
    let hlc = format!(
        "(SELECT j.value FROM json_each(\"{table}\".{COLUMN_HLCS_COLUMN}) j \
         WHERE j.key = ?1 COLLATE NOCASE LIMIT 1)"
    );
    let old_path = format!("'$.\"' || {key} || '\"'");
    tx.execute(
        &format!(
            "UPDATE \"{table}\" SET \
             {COLUMN_HLCS_COLUMN} = json_set(json_remove({COLUMN_HLCS_COLUMN}, {old_path}), \
               '$.\"' || ?2 || '\"', {hlc}), \
             {COLUMN_SIGS_COLUMN} = json_patch( \
               json_remove(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), {old_path}), \
               json_object(?2, {SIGN_FUNCTION_NAME}(?3, ?2, {hlc}, \"{new}\"{pk_args}))) \
             WHERE {key} IS NOT NULL"
        ),
        [old, new, table],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}
