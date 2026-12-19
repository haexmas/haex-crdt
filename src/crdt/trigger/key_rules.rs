//! The rules a synced table's key must meet, checked at every trigger setup
//! and on every open.

use rusqlite::{Connection, Result as RusqliteResult};

use super::{ColumnInfo, CrdtSetupError};

/// Checks that `table_name`, with the columns `columns`, is keyed by one
/// column that is no foreign key and admits no `NULL`, and returns the
/// key's name. Keys travel unencrypted, so they hold an id, never user
/// data or a reference to another row; a `NULL` names no row. Runs at every
/// trigger setup and, through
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
    match pks.as_slice() {
        [] => Err(CrdtSetupError::PrimaryKeyMissing {
            table_name: table_name.to_string(),
        }),
        [key] => {
            if is_foreign_key(conn, table_name, key)? {
                return Err(CrdtSetupError::PrimaryKeyForeignKey {
                    table_name: table_name.to_string(),
                    column_name: key.clone(),
                });
            }
            if key_admits_null(conn, table_name, key)? {
                return Err(CrdtSetupError::PrimaryKeyNullable {
                    table_name: table_name.to_string(),
                    column_name: key.clone(),
                });
            }
            Ok(pks)
        }
        _ => Err(CrdtSetupError::PrimaryKeyComposite {
            table_name: table_name.to_string(),
            columns: pks.join(", "),
        }),
    }
}

/// Whether `column` of `table_name` is part of a foreign key.
fn is_foreign_key(conn: &Connection, table_name: &str, column: &str) -> RusqliteResult<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_foreign_key_list(?1) WHERE \"from\" = ?2)",
        [table_name, column],
        |r| r.get(0),
    )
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
