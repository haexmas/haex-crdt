//! A delete that loses to a newer write of its row.
//!
//! Both sides of the conflict must reach the same verdict from the HLCs that
//! actually travel. The peer that deleted the row brings it back once a
//! column change newer than the delete arrives (the insert-site shadow
//! check). The peer that holds the row therefore keeps it only if a column
//! it would ship is newer than the delete ([`newest_shipped_hlc`]): the
//! row-level HLC also moves on an update that changes no value, and such an
//! update ships nothing that could bring the row back over there.
//!
//! Keeping the row is not enough on its own. The deleting peer receives only
//! the columns written after the delete; the older ones it has deleted, and
//! no peer offers them again, since a scan with a cursor or an origin filter
//! passes over them. It would hold the row with those columns empty, or
//! refuse it for a NOT NULL column. The peer that keeps the row therefore
//! stamps every column of it anew ([`restamp_row`]), so the whole row ships
//! as a write of this store, newer than the delete. Once every column is
//! newer, a replay of the same delete leaves the row alone.

use rusqlite::{ToSql, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{hlc_is_newer, hlc_max, HlcService};
use crate::crdt::scanner::partition_columns;
use crate::crdt::trigger::ColumnInfo;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;

/// The columns a scan emits, by the scanner's own rule.
pub(super) fn shipped_columns(schema: &[ColumnInfo]) -> Vec<&str> {
    partition_columns(schema)
        .1
        .into_iter()
        .map(|c| c.name.as_str())
        .collect()
}

/// The HLC a scan ships for each of `columns`: the column's own HLC, else
/// the row-level one, and `None` if neither is set — the scanner's rule.
pub(super) fn shipped_hlcs<'a>(
    columns: &[&str],
    row_hlc: &'a str,
    column_hlcs: &'a serde_json::Map<String, JsonValue>,
) -> Vec<Option<&'a str>> {
    let row_hlc = Some(row_hlc).filter(|h| !h.is_empty());
    columns
        .iter()
        .map(|column| {
            column_hlcs
                .get(*column)
                .and_then(JsonValue::as_str)
                .filter(|h| !h.is_empty())
                .or(row_hlc)
        })
        .collect()
}

/// The newest HLC among `shipped`; for a row without shipped columns (a
/// primary-key-only table) the row-level HLC, as nothing else describes it.
pub(super) fn newest_shipped_hlc<'a>(
    shipped: &[Option<&'a str>],
    row_hlc: &'a str,
) -> Option<&'a str> {
    if shipped.is_empty() {
        return Some(row_hlc).filter(|h| !h.is_empty());
    }
    hlc_max(shipped.iter().flatten().copied())
}

/// True if a column of the row ships with an HLC that is not newer than the
/// delete, so the deleting peer cannot get it back without a new stamp.
pub(super) fn needs_restamp(shipped: &[Option<&str>], delete_hlc: &str) -> bool {
    shipped
        .iter()
        .any(|hlc| !hlc.is_some_and(|hlc| hlc_is_newer(hlc, delete_hlc)))
}

/// Stamps every shipped column of the row `where_clause` names, and the row
/// itself, with a fresh HLC of this store newer than `newest_seen`, and
/// marks the table dirty so a scan offers the row again.
///
/// The column signatures are left as they are, as on any local write.
pub(super) fn restamp_row(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    table_name: &str,
    columns: &[&str],
    where_clause: &str,
    pk_params: &[&dyn ToSql],
    newest_seen: &str,
) -> Result<()> {
    hlc_service
        .advance_past_remote(newest_seen)
        .map_err(DatabaseError::from)?;
    let stamp = hlc_service
        .new_timestamp_and_persist(tx)
        .map_err(DatabaseError::from)?
        .to_string();

    // `?1` is the stamp; the bare `?` of the WHERE clause number on from 2.
    let paths: String = columns
        .iter()
        .map(|column| format!(", '$.{column}', ?1"))
        .collect();
    let sql = format!(
        "UPDATE \"{table_name}\" SET {HLC_TIMESTAMP_COLUMN} = ?1, \
         {COLUMN_HLCS_COLUMN} = json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'){paths}) \
         WHERE {where_clause}"
    );
    let mut params: Vec<&dyn ToSql> = vec![&stamp];
    params.extend_from_slice(pk_params);
    tx.execute(&sql, params.as_slice())?;

    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
             VALUES (?1, datetime('now')) \
             ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
        ),
        [table_name],
    )?;
    Ok(())
}
