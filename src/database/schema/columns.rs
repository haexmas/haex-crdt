//! The shipped columns of every synced table. Part of [`super`].

use std::collections::HashMap;

use rusqlite::Connection;

use super::SyncedColumns;
use crate::crdt::columns::HLC_TIMESTAMP_COLUMN;
use crate::crdt::trigger::is_safe_identifier;
use crate::db::core::execute::is_crdt_meta_column;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// Shipped columns of every table that currently carries CRDT metadata.
pub(crate) fn synced_table_columns(conn: &Connection) -> Result<SyncedColumns> {
    ColumnReader::default().read(conn)
}

/// Reads [`synced_table_columns`] again and again while migrations run. A
/// table's columns follow from its definition alone, so only a table whose
/// definition differs from the last read is asked for them: asking every
/// table after each migration makes opening a new store slow.
#[derive(Default)]
pub(crate) struct ColumnReader {
    tables: HashMap<String, Table>,
}

struct Table {
    definition: String,
    /// `None` for a table that is not synced.
    shipped: Option<Vec<String>>,
}

impl ColumnReader {
    pub fn read(&mut self, conn: &Connection) -> Result<SyncedColumns> {
        let mut known = std::mem::take(&mut self.tables);
        let mut synced = SyncedColumns::new();
        for (name, definition) in definitions(conn).map_err(DatabaseError::from)? {
            let table = match known.remove(&name) {
                Some(table) if table.definition == definition => table,
                _ => Table {
                    shipped: shipped_columns(conn, &name)?,
                    definition,
                },
            };
            if let Some(columns) = &table.shipped {
                synced.insert(name.clone(), columns.clone());
            }
            self.tables.insert(name, table);
        }
        Ok(synced)
    }
}

/// The name and the `CREATE TABLE` text of every table; SQLite keeps the text
/// in step with every `ALTER TABLE`. Its own tables can have none.
fn definitions(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND sql IS NOT NULL")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

/// Read from `main`, as the definition is: a temporary table of the same name
/// would otherwise answer, and its columns stay known after it is gone.
fn shipped_columns(conn: &Connection, table: &str) -> Result<Option<Vec<String>>> {
    let columns = conn
        .prepare_cached("SELECT name FROM pragma_table_info(?1, 'main') ORDER BY cid")
        .and_then(|mut statement| {
            statement
                .query_map([table], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        })
        .map_err(DatabaseError::from)?;
    if !columns.iter().any(|name| name == HLC_TIMESTAMP_COLUMN) {
        return Ok(None);
    }
    // The triggers of a synced table could not use such a name.
    if !is_safe_identifier(table) {
        return Err(
            DatabaseError::from(rusqlite::Error::InvalidParameterName(format!(
                "Invalid or unsafe table name provided: {table}"
            )))
            .into(),
        );
    }
    Ok(Some(
        columns
            .into_iter()
            .filter(|name| !is_crdt_meta_column(name))
            .collect(),
    ))
}

#[cfg(test)]
#[path = "columns_tests.rs"]
mod tests;
