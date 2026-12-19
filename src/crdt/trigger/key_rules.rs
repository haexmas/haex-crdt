//! The rules a synced table's key must meet, checked at every trigger setup
//! and on every open.

use rusqlite::{Connection, Result as RusqliteResult};

use super::{ColumnInfo, CrdtSetupError};

/// Checks that `table_name`, with the columns `columns`, has a primary key
/// and that no key column admits `NULL`, and returns the key's columns in
/// table order. The key may span several columns and hold references to
/// other rows: its values travel as the crate ships them, and hiding them
/// from a sync server is the transport's task. A `NULL` names no row. Runs
/// at every trigger setup and, through
/// [`crate::db::init::ensure_triggers_for_all_tables`], on every open.
pub(crate) fn check_primary_key(
    conn: &Connection,
    table_name: &str,
    columns: &[ColumnInfo],
) -> Result<Vec<String>, CrdtSetupError> {
    let pks: Vec<String> = columns
        .iter()
        .filter(|c| c.is_pk)
        .map(|c| c.name.clone())
        .collect();
    if pks.is_empty() {
        return Err(CrdtSetupError::PrimaryKeyMissing {
            table_name: table_name.to_string(),
        });
    }
    for key in &pks {
        if key_admits_null(conn, table_name, key)? {
            return Err(CrdtSetupError::PrimaryKeyNullable {
                table_name: table_name.to_string(),
                column_name: key.clone(),
            });
        }
    }
    Ok(pks)
}

/// Whether the key column `key` of `table_name` admits `NULL`. A `WITHOUT
/// ROWID` table refuses `NULL` in its key, and so does an alias of the
/// rowid: an `INTEGER PRIMARY KEY` that SQLite keys the table by, so it
/// builds no index for it. `INTEGER PRIMARY KEY DESC` is no alias and gets
/// one. Any other key column must be declared `NOT NULL`.
fn key_admits_null(conn: &Connection, table_name: &str, key: &str) -> RusqliteResult<bool> {
    conn.query_row(
        "SELECT NOT (\
           COALESCE((SELECT wr FROM pragma_table_list \
                     WHERE schema = 'main' AND name = ?1), 0) \
           OR (SELECT \"notnull\" FROM pragma_table_info(?1) WHERE name = ?2) \
           OR ((SELECT upper(type) FROM pragma_table_info(?1) WHERE name = ?2) = 'INTEGER' \
               AND NOT EXISTS (SELECT 1 FROM pragma_index_list(?1) WHERE origin = 'pk')))",
        [table_name, key],
        |r| r.get(0),
    )
}
