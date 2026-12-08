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
//! stamps every known shipped column that is not already newer than the
//! delete ([`restamp_row`]), so older values ship as writes of this store.
//! Newer columns keep their original HLC, allowing later source writes to
//! win. Columns absent from a non-empty HLC map stay absent, and a replay of
//! the same delete leaves the row alone.

use rusqlite::{ToSql, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{hlc_is_newer, hlc_max, HlcService};
use crate::crdt::scanner::{partition_columns, shipped_hlc};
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

/// The HLC a scan ships for each of `columns`, `None` for one it ships
/// none for, by the scanner's rule ([`shipped_hlc`]).
pub(super) fn shipped_hlcs<'a>(
    columns: &[&str],
    row_hlc: &'a str,
    column_hlcs: &'a serde_json::Map<String, JsonValue>,
) -> Vec<Option<&'a str>> {
    columns
        .iter()
        .map(|column| {
            let own = column_hlcs.get(*column).and_then(JsonValue::as_str);
            shipped_hlc(own, Some(row_hlc), column_hlcs.is_empty())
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

/// The shipped columns whose HLC is not newer than the delete: the deleting
/// peer has lost them and cannot get them back without a new stamp. A column
/// that ships no HLC (absent from a non-empty column-HLC map) is not among
/// them, since this store has no write of it to ship either. Empty when
/// every column the row ships is already newer, so a replay of the same
/// delete stamps nothing.
pub(super) fn columns_to_restamp(
    columns: &[&str],
    shipped: &[Option<&str>],
    delete_hlc: &str,
) -> Vec<String> {
    columns
        .iter()
        .zip(shipped)
        .filter(|(_, hlc)| hlc.is_some_and(|hlc| !hlc_is_newer(hlc, delete_hlc)))
        .map(|(column, _)| (*column).to_string())
        .collect()
}

/// The row a delete lost to and the columns of it to stamp anew.
pub(super) struct RestampSpec<'a> {
    pub table_name: &'a str,
    pub columns: &'a [String],
    pub where_clause: &'a str,
    pub pk_params: &'a [&'a dyn ToSql],
    pub newest_seen: &'a str,
    pub has_sigs_column: bool,
}

/// Stamps `columns` and the row with a fresh HLC of this store just after
/// `newest_seen`, and marks the table dirty so a scan offers them again.
///
/// A column signature covers the column's HLC, so the old signatures of the
/// stamped columns no longer match: they are removed, and the stamped
/// columns ship unsigned, like any other value this crate stamps without a
/// signature of its own. Signatures of the other columns stay.
pub(super) fn restamp_row(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    restamp: RestampSpec<'_>,
) -> Result<()> {
    let stamp = hlc_service
        .restamp_timestamp_and_persist(tx, restamp.newest_seen)
        .map_err(DatabaseError::from)?
        .to_string();

    // `?1` is the stamp; the bare `?` of the WHERE clause number on from 2.
    let paths: String = restamp
        .columns
        .iter()
        .map(|column| format!(", '$.{column}', ?1"))
        .collect();
    let removed: String = restamp
        .columns
        .iter()
        .map(|column| format!(", '$.{column}'"))
        .collect();
    let signature_assignment = if restamp.has_sigs_column {
        format!(
            "{COLUMN_SIGS_COLUMN} = CASE WHEN json_valid({COLUMN_SIGS_COLUMN}) \
             THEN json_remove({COLUMN_SIGS_COLUMN}{removed}) \
             ELSE {COLUMN_SIGS_COLUMN} END, "
        )
    } else {
        String::new()
    };
    let sql = format!(
        "UPDATE \"{}\" SET {HLC_TIMESTAMP_COLUMN} = ?1, {signature_assignment}\
         {COLUMN_HLCS_COLUMN} = json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'){paths}) \
         WHERE {}",
        restamp.table_name, restamp.where_clause
    );
    let mut params: Vec<&dyn ToSql> = vec![&stamp];
    params.extend_from_slice(restamp.pk_params);
    tx.execute(&sql, params.as_slice())?;

    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
             VALUES (?1, datetime('now')) \
             ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
        ),
        [restamp.table_name],
    )?;
    Ok(())
}
