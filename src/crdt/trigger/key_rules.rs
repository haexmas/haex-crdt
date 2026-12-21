//! The rules a synced table's key and `UNIQUE` indexes must meet, checked
//! at every trigger setup and on every open.

use rusqlite::{Connection, Result as RusqliteResult};

use super::{ColumnInfo, CrdtSetupError, UniqueIndexReason};
use crate::crdt::unique_index::unique_indexes;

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
    // Signed row keys and tombstones compare exact values. A column's
    // default (used by WHERE) can differ from its primary index collation.
    let (index, rowid_alias) = crate::crdt::unique_index::primary_key(conn, table_name)?;
    for key in index {
        let (_, collation, ..) =
            conn.column_metadata(Some("main"), table_name, key.name.as_str())?;
        if (!rowid_alias && !key.collation.eq_ignore_ascii_case("BINARY"))
            || collation.is_some_and(|c| !c.to_bytes().eq_ignore_ascii_case(b"BINARY"))
        {
            return Err(CrdtSetupError::PrimaryKeyCollation {
                table_name: table_name.to_string(),
                column_name: key.name,
            });
        }
    }
    // Also check tables with current triggers on open. The scanner
    // emits one change per tracked non-key column.
    if pks.len() > 1
        && columns
            .iter()
            .all(|c| c.is_pk || c.name.ends_with("_no_sync"))
    {
        return Err(CrdtSetupError::MissingMembershipColumn {
            table_name: table_name.to_string(),
        });
    }

    Ok(pks)
}

/// Checks that every `UNIQUE` index of `table_name` other than its key can
/// resolve a collision of two stores: a plain index needs a nullable column
/// whose claim can be cleared, or a name ending in `_merge` so the rows
/// merge. A partial or expression index is refused either way: a `NULL`
/// cannot be relied on to end a collision there. Runs where
/// [`check_primary_key`] runs.
pub(crate) fn check_unique_indexes(
    conn: &Connection,
    table_name: &str,
) -> Result<(), CrdtSetupError> {
    for index in unique_indexes(conn, table_name)? {
        if index.redundant_with_primary_key {
            continue;
        }
        let reason = if index.partial {
            UniqueIndexReason::Partial
        } else if index.has_expression {
            UniqueIndexReason::Expression
        } else if !index.is_merge && index.nullable.is_empty() {
            UniqueIndexReason::NotNullWithoutMerge
        } else {
            continue;
        };
        return Err(CrdtSetupError::UniqueIndexUnresolvable {
            table_name: table_name.to_string(),
            index_name: index.name,
            reason,
        });
    }
    Ok(())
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
