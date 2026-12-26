//! Triggers a table carries under another table's name, because a rename took
//! them along. Part of [`super`].

use std::collections::HashSet;

use rusqlite::{Connection, Transaction};

use super::{
    create_column_triggers, drop_column_triggers, drop_trigger_sql, drop_triggers_for_table,
    generate_delete_trigger_sql, generate_update_trigger_sql, get_table_schema, is_crdt_trigger,
    is_safe_identifier, tracked_columns, trigger_columns, CrdtSetupError, DELETE_TRIGGER_TPL,
    INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL,
};
use crate::crdt::columns::DELETED_ROWS_TABLE;

/// Creates every update trigger again under its name: the one for a consumer
/// migration that writes, if `migrating`, or the ordinary one. A table that
/// breaks a rule of synced tables is not refused here: a later migration may
/// still change it, and the open checks it.
pub(crate) fn renew_update_triggers(tx: &Transaction, migrating: bool) -> rusqlite::Result<()> {
    let triggers = tx
        .prepare("SELECT name, tbl_name FROM sqlite_master WHERE type = 'trigger'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    for (trigger, table) in triggers {
        if !is_crdt_trigger(&trigger) || !trigger.ends_with("_update") {
            continue;
        }
        let (pks, tracked) = unchecked_trigger_columns(tx, &table)?;
        tx.execute_batch(&drop_trigger_sql(&trigger))?;
        tx.execute_batch(&generate_update_trigger_sql(
            &trigger, &table, &tracked, &pks, migrating,
        ))?;
    }
    Ok(())
}

/// The key and tracked columns of `table_name` in the middle of a migration,
/// which may break a rule of synced tables until a later statement.
fn unchecked_trigger_columns(
    tx: &Transaction,
    table_name: &str,
) -> rusqlite::Result<(Vec<String>, Vec<String>)> {
    let columns = get_table_schema(tx, table_name)?;
    let mut tracked = tracked_columns(&columns);
    tracked.retain(|name| is_safe_identifier(name));
    let keys = columns.into_iter().filter(|column| column.is_pk);
    Ok((keys.map(|column| column.name).collect(), tracked))
}

/// The table name `delete_trigger` was made for.
fn named_for(delete_trigger: &str) -> Option<&str> {
    let (before, after) = DELETE_TRIGGER_TPL.split_once("{TABLE_NAME}")?;
    delete_trigger.strip_prefix(before)?.strip_suffix(after)
}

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
    Ok(create_column_triggers(
        tx,
        table_name,
        named_for(delete_trigger).unwrap_or(table_name),
        &cols_to_track,
        &pks,
    )?)
}

/// Creates the triggers of a table a migration just renamed again under the
/// names they have, so that what later statements of the migration write and
/// delete is recorded under the new table name. The names stay: they tell the
/// migration's end that the table was renamed. The rules of synced tables are not
/// checked here: a later statement may still meet them. [`check_synced_table`]
/// does so before the last pending migration commits.
pub(crate) fn retarget_triggers(tx: &Transaction, table_name: &str) -> Result<(), CrdtSetupError> {
    let Some(delete_trigger) = delete_trigger_of(tx, table_name)? else {
        return Ok(());
    };
    // Without column triggers the table waits for its first synced column.
    let (pks, tracked) = unchecked_trigger_columns(tx, table_name)?;
    if drop_column_triggers(tx, table_name)? {
        let named_for = named_for(&delete_trigger).unwrap_or(table_name);
        create_column_triggers(tx, table_name, named_for, &tracked, &pks)?;
    }
    tx.execute_batch(&drop_trigger_sql(&delete_trigger))?;
    tx.execute_batch(&generate_delete_trigger_sql(
        &delete_trigger,
        table_name,
        &pks,
    ))?;
    Ok(())
}

/// Creates the triggers of `table_name` again after a migration added columns
/// to it, so later migrations stamp them. The rules of synced tables are not
/// checked here: a later migration may still meet them, as when an old store
/// catches up with several. [`check_synced_table`] does so in the end.
pub(crate) fn renew_triggers(tx: &Transaction, table_name: &str) -> Result<(), CrdtSetupError> {
    let (pks, tracked) = unchecked_trigger_columns(tx, table_name)?;
    if pks.is_empty() {
        return Ok(());
    }
    drop_triggers_for_table(tx, table_name)?;
    create_column_triggers(tx, table_name, table_name, &tracked, &pks)?;
    if table_name != DELETED_ROWS_TABLE {
        let trigger_name = DELETE_TRIGGER_TPL.replace("{TABLE_NAME}", table_name);
        tx.execute_batch(&generate_delete_trigger_sql(
            &trigger_name,
            table_name,
            &pks,
        ))?;
    }
    Ok(())
}

/// Checks that a table meets the rules of synced tables, so a migration does
/// not commit what the open would then refuse for good.
pub(crate) fn check_synced_table(tx: &Transaction, table_name: &str) -> Result<(), CrdtSetupError> {
    let columns = get_table_schema(tx, table_name)?;
    trigger_columns(tx, table_name, &columns).map(|_| ())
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

/// Every table [`has_misplaced_triggers`] holds for, read at once: a question
/// per table after each migration makes opening a new store slow.
pub(crate) fn tables_with_misplaced_triggers(
    conn: &Connection,
) -> rusqlite::Result<HashSet<String>> {
    let triggers = conn
        .prepare("SELECT tbl_name, name FROM sqlite_master WHERE type = 'trigger'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    Ok(triggers
        .into_iter()
        .filter(|(table, name)| is_crdt_trigger(name) && !own_triggers(table).contains(name))
        .map(|(table, _)| table)
        .collect())
}

/// The names of the triggers made for `table_name`.
fn own_triggers(table_name: &str) -> [String; 3] {
    [INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL, DELETE_TRIGGER_TPL]
        .map(|template| template.replace("{TABLE_NAME}", table_name))
}

fn misplaced_triggers(conn: &Connection, table_name: &str) -> rusqlite::Result<Vec<String>> {
    let own = own_triggers(table_name);
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?
        .query_map([table_name], |row| row.get::<_, String>(0))?
        .filter(|name| {
            name.as_ref()
                .map_or(true, |name| is_crdt_trigger(name) && !own.contains(name))
        })
        .collect()
}
