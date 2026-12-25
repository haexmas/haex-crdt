//! Renamed (spec 007) and dropped columns of a synced table. Part of
//! [`super`].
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
//!
//! A dropped column takes both entries and its queued resends with it, so a
//! column added again under the name starts without them.

use rusqlite::{OptionalExtension, Transaction};
use sqlparser::ast::{AlterTableOperation, Statement};

use super::delete_log::move_delete_log;
use super::{
    added_columns, baseline_added_columns, crdt_table, main_table, renamed_to, trigger_gate,
};
use crate::crdt::apply::toggle_triggers;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, SIGN_FUNCTION_NAME};
use crate::crdt::trigger::{
    delete_trigger_of, drop_column_triggers, get_table_schema, has_misplaced_triggers,
    is_safe_identifier, recreate_misplaced_column_triggers, retarget_triggers,
    setup_triggers_for_table, CrdtSetupError,
};
use crate::db::core::parse_sql_statements;
use crate::db::core::parsing::bare_words;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::table_names::TABLE_RESEND;

const NO_SYNC: &str = "_no_sync";

/// One column rename in a synced table: the table's stored name, the old
/// column's stored name (read before the rename ran) and the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnRename {
    pub table: String,
    pub old: String,
    pub new: String,
}

/// A change a migration statement makes to a column or the name of a synced
/// table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ColumnChange {
    Added { table: String, column: String },
    Renamed(ColumnRename),
    Dropped { table: String, column: String },
    TableRenamed { from: String, to: String },
}

/// The columns `operations` drop, as the statement spells them.
pub(crate) fn dropped_columns(operations: &[AlterTableOperation]) -> Vec<String> {
    operations
        .iter()
        .filter_map(|operation| match operation {
            AlterTableOperation::DropColumn { column_names, .. } => Some(column_names),
            _ => None,
        })
        .flatten()
        .map(|name| name.value.clone())
        .collect()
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

/// Before `sql` runs in a consumer migration: the column renames and drops it
/// will make in synced tables, with the stored names of table and renamed
/// column. A statement that renames or drops a column but that sqlparser
/// cannot read is refused: its records would stay under the old name
/// unnoticed.
pub(crate) fn column_changes_in(tx: &Transaction, sql: &str) -> Result<Vec<ColumnChange>> {
    let statements = match parse_sql_statements(sql) {
        Ok(statements) => statements,
        Err(_) if changes_a_column(sql) => {
            return Err(DatabaseError::UnsupportedStatement {
                reason: "a migration that renames or drops a column must be one the crate can \
                         read, so the column's records follow it"
                    .to_string(),
                sql: sql.to_string(),
            }
            .into());
        }
        Err(_) => return Ok(Vec::new()),
    };
    let mut changes = Vec::new();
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
        changes.extend(
            renamed_to(&alter.operations).map(|to| ColumnChange::TableRenamed {
                from: actual.clone(),
                to,
            }),
        );
        let mut pairs = renamed_columns(&alter.operations);
        resolve_stored_names(tx, &actual, &mut pairs)?;
        changes.extend(pairs.into_iter().map(|(old, new)| {
            ColumnChange::Renamed(ColumnRename {
                table: actual.clone(),
                old,
                new,
            })
        }));
        changes.extend(
            dropped_columns(&alter.operations)
                .into_iter()
                .map(|column| ColumnChange::Dropped {
                    table: actual.clone(),
                    column,
                }),
        );
        changes.extend(added_columns(&alter.operations).into_iter().map(|column| {
            ColumnChange::Added {
                table: actual.clone(),
                column,
            }
        }));
    }
    Ok(changes)
}

/// Whether a statement sqlparser cannot read may rename or drop a column. One
/// that does not even tokenize (an unterminated comment, which SQLite
/// accepts) counts when its text holds `ALTER` and `RENAME` or `DROP`
/// anywhere.
fn changes_a_column(sql: &str) -> bool {
    match bare_words(sql) {
        Some(words) => {
            words.first().is_some_and(|w| w == "ALTER")
                && words.windows(2).any(|pair| {
                    matches!(pair[0].as_str(), "RENAME" | "DROP") && pair[1] == "COLUMN"
                })
        }
        None => {
            let upper = sql.to_ascii_uppercase();
            upper.contains("ALTER") && (upper.contains("RENAME") || upper.contains("DROP"))
        }
    }
}

/// Runs a migration statement that makes `changes` (see
/// [`column_changes_in`]) and keeps the columns' records and the triggers in
/// step with it. Returns the delete trigger of a table whose other
/// triggers have to wait (see [`restore_triggers`]), if any.
pub(crate) fn run_column_changes(
    tx: &Transaction,
    sql: &str,
    changes: &[ColumnChange],
) -> Result<Option<String>> {
    // SQLite refuses to drop a column a trigger names.
    let mut stale = None;
    if let Some(table) = changes.iter().find_map(|change| match change {
        ColumnChange::Dropped { table, .. } => Some(table),
        ColumnChange::Added { .. }
        | ColumnChange::Renamed(_)
        | ColumnChange::TableRenamed { .. } => None,
    }) {
        if drop_column_triggers(tx, table).map_err(DatabaseError::from)? {
            stale = delete_trigger_of(tx, table).map_err(DatabaseError::from)?;
        }
    }
    tx.execute(sql, [])?;
    for change in changes {
        match change {
            ColumnChange::Renamed(rename) => {
                if let Some(trigger) = complete_rename(tx, rename)? {
                    stale = Some(trigger);
                }
            }
            // Added: an earlier column of the name may have left records in a
            // rebuild, which copies them unchanged.
            ColumnChange::Added { table, column } | ColumnChange::Dropped { table, column } => {
                drop_column_records(tx, table, std::slice::from_ref(column))?;
            }
            // The migration's end signs the table again as a whole.
            ColumnChange::TableRenamed { from, to } => {
                move_delete_log(tx, from, to)?;
                retarget_triggers(tx, to).map_err(DatabaseError::from)?;
            }
        }
    }
    match stale {
        Some(delete_trigger) => restore_triggers(tx, delete_trigger),
        None => Ok(None),
    }
}

/// Sets up again the triggers of the table that carries `delete_trigger`,
/// after a statement changed its columns. A table without a synced data
/// column waits: a later statement of the migration may add one, and the
/// migration's end refuses the table otherwise. Returns the delete trigger
/// of a table that waits: it stays and follows the table through a rename.
pub(crate) fn restore_triggers(tx: &Transaction, delete_trigger: String) -> Result<Option<String>> {
    let table = tx
        .query_row(
            "SELECT tbl_name FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
            [&delete_trigger],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(DatabaseError::from)?;
    // Without the trigger the migration dropped the table.
    let Some(table) = table else {
        return Ok(None);
    };
    let misplaced = has_misplaced_triggers(tx, &table).map_err(DatabaseError::from)?;
    let restored = if misplaced {
        recreate_misplaced_column_triggers(tx, &table, &delete_trigger)
    } else {
        setup_triggers_for_table(tx, &table, true).map(|_| ())
    };
    match restored {
        Err(CrdtSetupError::MissingMembershipColumn { .. }) => {
            drop_column_triggers(tx, &table).map_err(DatabaseError::from)?;
            Ok(Some(delete_trigger))
        }
        done => Ok(done.map(|()| None).map_err(DatabaseError::from)?),
    }
}

/// Moves the records of a rename that ran (see [`move_renamed_columns`]).
/// Returns the delete trigger of a table that has its own triggers: they are
/// set up again at once, so a later statement of the same migration stamps
/// the column under its new name. A table that still carries the triggers of
/// an earlier name keeps them: they tell the migration's end that it was
/// renamed, which signs it again as a whole.
fn complete_rename(tx: &Transaction, rename: &ColumnRename) -> Result<Option<String>> {
    let pair = [(rename.old.clone(), rename.new.clone())];
    move_renamed_columns(tx, &rename.table, &pair)?;
    if has_misplaced_triggers(tx, &rename.table).map_err(DatabaseError::from)? {
        return Ok(None);
    }
    Ok(delete_trigger_of(tx, &rename.table).map_err(DatabaseError::from)?)
}

/// Removes the records and queued resends of columns `table` no longer has.
pub(crate) fn drop_column_records(tx: &Transaction, table: &str, columns: &[String]) -> Result<()> {
    if columns.is_empty() {
        return Ok(());
    }
    without_triggers(tx, || {
        columns
            .iter()
            .try_for_each(|column| drop_records(tx, table, column))
    })
}

/// Runs `f` with the triggers switched off, so that it stamps nothing.
pub(super) fn without_triggers(tx: &Transaction, f: impl FnOnce() -> Result<()>) -> Result<()> {
    let previous = trigger_gate(tx)?;
    toggle_triggers(tx, "0")?;
    let done = f();
    // The error of `f` comes first; the gate is restored either way.
    let restored = toggle_triggers(tx, &previous);
    done.and(restored)
}

/// Moves the HLC, the signature and the queued resends of every row of
/// `table` from each rename's old column name (its stored name, see [`resolve_stored_names`])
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
    without_triggers(tx, || {
        renames.iter().try_for_each(|(old, new)| {
            match (old.ends_with(NO_SYNC), new.ends_with(NO_SYNC)) {
                (_, true) => drop_records(tx, table, old),
                (true, false) => baseline_added_columns(tx, table, std::slice::from_ref(new)),
                (false, false) => move_one(tx, table, old, new),
            }
        })
    })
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

/// The map left when its last entry goes. An empty map would say that every
/// column carries the row's HLC, but the columns still there never arrived.
/// No column can have an empty name.
const NO_COLUMN_HLCS: &str = r#"{"":""}"#;

fn drop_records(tx: &Transaction, table: &str, old: &str) -> Result<()> {
    let key = stored_key(table);
    let path = format!("'$.\"' || {key} || '\"'");
    tx.execute(
        &format!(
            "UPDATE \"{table}\" SET \
             {COLUMN_HLCS_COLUMN} = COALESCE(\
             NULLIF(json_remove({COLUMN_HLCS_COLUMN}, {path}), '{{}}'), '{NO_COLUMN_HLCS}'), \
             {COLUMN_SIGS_COLUMN} = json_remove({COLUMN_SIGS_COLUMN}, {path}) \
             WHERE {key} IS NOT NULL"
        ),
        [old],
    )
    .map_err(DatabaseError::from)?;
    tx.execute(
        &format!(
            "DELETE FROM {TABLE_RESEND} WHERE table_name = ?1 AND column_name = ?2 COLLATE NOCASE"
        ),
        [table, old],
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
    // `OR REPLACE`: an entry left under the new name is for no column.
    tx.execute(
        &format!(
            "UPDATE OR REPLACE {TABLE_RESEND} SET column_name = ?3 \
             WHERE table_name = ?1 AND column_name = ?2 COLLATE NOCASE"
        ),
        [table, old, new],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}
