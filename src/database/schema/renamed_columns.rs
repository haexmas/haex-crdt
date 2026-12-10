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
use crate::crdt::trigger::get_table_schema;
use crate::db::core::parse_sql_statements;
use crate::db::error::DatabaseError;
use crate::error::Result;

const NO_SYNC: &str = "_no_sync";

/// One column rename: the old name as the statement wrote it, and the new
/// one.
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

/// The column renames `statement` makes, with the table they rename in
/// (unqualified or in `main`); empty for every other statement.
fn column_renames(statement: &Statement) -> Vec<ColumnRename> {
    let Statement::AlterTable(alter) = statement else {
        return Vec::new();
    };
    let Some(table) = main_table(&alter.name) else {
        return Vec::new();
    };
    renamed_columns(&alter.operations)
        .into_iter()
        .map(|(old, new)| ColumnRename {
            table: table.clone(),
            old,
            new,
        })
        .collect()
}

/// After `sql` ran in a consumer migration: moves the records of every
/// column it renamed in a synced table (see [`move_renamed_columns`]) and
/// returns those renames, with the table's stored name, so the pending
/// columns can follow. A statement sqlparser cannot read renames nothing
/// this can see; SQLite's `RENAME COLUMN` is one it reads.
pub(crate) fn move_columns_renamed_by(tx: &Transaction, sql: &str) -> Result<Vec<ColumnRename>> {
    let Ok(statements) = parse_sql_statements(sql) else {
        return Ok(Vec::new());
    };
    let mut moved = Vec::new();
    for rename in statements.iter().flat_map(column_renames) {
        let Some(table) = crdt_table(tx, &rename.table)? else {
            continue;
        };
        move_renamed_columns(tx, &table, &[(rename.old.clone(), rename.new.clone())])?;
        moved.push(ColumnRename { table, ..rename });
    }
    Ok(moved)
}

/// Moves the HLC and the signature of every row of `table` from each
/// rename's old column name to its new one and signs the value again under
/// the new name with the unchanged HLC. Rows without an entry under the old
/// name are left as they are. A column renamed to a `_no_sync` name loses
/// its records, since it never ships again; one renamed from such a name
/// gets the baseline of an added column, since it never had any. Runs right
/// after the rename statement, with the triggers switched off, so the move
/// itself stamps nothing.
pub(crate) fn move_renamed_columns(
    tx: &Transaction,
    table: &str,
    renames: &[(String, String)],
) -> Result<()> {
    if renames.is_empty() {
        return Ok(());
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
    toggle_triggers(tx, &previous)?;
    moved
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
