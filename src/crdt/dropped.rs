//! The columns this store dropped from its synced tables and has not added
//! again (spec 014). A peer that still has such a column sends values for
//! it: they are discarded, while a value for a column this store has never
//! had is held. The list belongs to the device and never syncs. Names match
//! exactly, as everywhere in sync.

use std::collections::BTreeSet;

use rusqlite::Connection;

use crate::db::error::DatabaseError;
use crate::table_names::TABLE_DROPPED_COLUMNS;

/// `(table, column)` pairs.
pub(crate) type DroppedColumns = BTreeSet<(String, String)>;

/// Whether `column` of `table` is on the list. Asked only for a column the
/// table lacks.
pub(crate) fn contains(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, DatabaseError> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT 1 FROM {TABLE_DROPPED_COLUMNS} WHERE table_name = ?1 AND column_name = ?2"
        ))?
        .exists([table, column])?)
}

/// The whole list; `None` while the crate's own migrations have not created
/// it yet.
pub(crate) fn read(conn: &Connection) -> Result<Option<DroppedColumns>, DatabaseError> {
    let exists = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([TABLE_DROPPED_COLUMNS])?;
    if !exists {
        return Ok(None);
    }
    let list = conn
        .prepare(&format!(
            "SELECT table_name, column_name FROM {TABLE_DROPPED_COLUMNS}"
        ))?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(list))
}

/// Replaces the list with `columns`.
pub(crate) fn replace(conn: &Connection, columns: &DroppedColumns) -> Result<(), DatabaseError> {
    conn.execute(&format!("DELETE FROM {TABLE_DROPPED_COLUMNS}"), [])?;
    let mut insert = conn.prepare(&format!(
        "INSERT INTO {TABLE_DROPPED_COLUMNS} (table_name, column_name) VALUES (?1, ?2)"
    ))?;
    for (table, column) in columns {
        insert.execute([table, column])?;
    }
    Ok(())
}
