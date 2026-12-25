//! Triggers a table carries under another table's name, because a rename took
//! them along. Part of [`super`].

use rusqlite::{Connection, Transaction};

use super::{
    create_column_triggers, drop_column_triggers, drop_trigger_sql, get_table_schema,
    is_crdt_trigger, trigger_columns, CrdtSetupError, DELETE_TRIGGER_TPL, INSERT_TRIGGER_TPL,
    UPDATE_TRIGGER_TPL,
};

/// Creates the insert and update triggers of a renamed table again, under
/// the earlier name its `delete_trigger` carries. Its own name may be taken:
/// after a swap, the triggers of that name sit on the other table. The
/// earlier name also tells the migration's end that the table was renamed.
pub(crate) fn recreate_misplaced_column_triggers(
    tx: &Transaction,
    table_name: &str,
    delete_trigger: &str,
) -> Result<(), CrdtSetupError> {
    let columns = get_table_schema(tx, table_name)?;
    let (pks, cols_to_track) = trigger_columns(tx, table_name, &columns)?;
    drop_column_triggers(tx, table_name)?;
    let (before, after) = DELETE_TRIGGER_TPL
        .split_once("{TABLE_NAME}")
        .unwrap_or_default();
    let named_for = delete_trigger
        .strip_prefix(before)
        .and_then(|name| name.strip_suffix(after))
        .unwrap_or(table_name);
    Ok(create_column_triggers(
        tx,
        table_name,
        named_for,
        &cols_to_track,
        &pks,
    )?)
}

/// Drops the CRDT triggers on `table_name` that were made for another table:
/// a rename carried them along, and they still sign and log their writes
/// under the old name. Returns whether there were any.
pub(crate) fn drop_misplaced_triggers(
    tx: &Transaction,
    table_name: &str,
) -> rusqlite::Result<bool> {
    let misplaced = misplaced_triggers(tx, table_name)?;
    for trigger in &misplaced {
        tx.execute_batch(&drop_trigger_sql(trigger))?;
    }
    Ok(!misplaced.is_empty())
}

/// The delete trigger `table_name` carries. SQLite keeps it under its first
/// name when the table is renamed.
pub(crate) fn delete_trigger_of(
    conn: &Connection,
    table_name: &str,
) -> rusqlite::Result<Option<String>> {
    let names = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?
        .query_map([table_name], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(names
        .into_iter()
        .find(|name| is_crdt_trigger(name) && name.ends_with("_delete")))
}

/// Whether `table_name` carries any CRDT trigger created for another table.
pub(crate) fn has_misplaced_triggers(
    conn: &Connection,
    table_name: &str,
) -> rusqlite::Result<bool> {
    Ok(!misplaced_triggers(conn, table_name)?.is_empty())
}

fn misplaced_triggers(conn: &Connection, table_name: &str) -> rusqlite::Result<Vec<String>> {
    let own = [INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL, DELETE_TRIGGER_TPL]
        .map(|template| template.replace("{TABLE_NAME}", table_name));
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?
        .query_map([table_name], |row| row.get::<_, String>(0))?
        .filter(|name| {
            name.as_ref()
                .map_or(true, |name| is_crdt_trigger(name) && !own.contains(name))
        })
        .collect()
}
