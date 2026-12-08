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
//! passes over them. The peer that keeps the row therefore queues its
//! shipped columns for resend ([`columns_to_resend`], spec 003, R9): they
//! ship again unchanged, with their own HLCs and signatures, as a delivery
//! of this store. The delivery carries the columns newer than the delete
//! too, so whichever store receives it brings the row back in the same
//! apply, whatever else has arrived there yet. Columns absent from a
//! non-empty HLC map stay absent, and a replay of the same delete queues
//! nothing new.

use serde_json::Value as JsonValue;

use crate::crdt::hlc::{hlc_is_newer, hlc_max};
use crate::crdt::scanner::{partition_columns, shipped_hlc};
use crate::crdt::trigger::ColumnInfo;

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

/// The columns to queue for resend when a row is kept against the delete
/// at `delete_hlc`: every column it ships, when at least one of them is not
/// newer than the delete, since the deleting peer has lost that one.
/// Empty when every shipped column is newer: those all reach the deleting
/// peer by their own writes. A column that ships no HLC (absent from a
/// non-empty column-HLC map) is never among them, since this store has no
/// write of it to ship.
pub(super) fn columns_to_resend<'a>(
    columns: &[&'a str],
    shipped: &[Option<&str>],
    delete_hlc: &str,
) -> Vec<&'a str> {
    let lost = shipped
        .iter()
        .flatten()
        .any(|hlc| !hlc_is_newer(hlc, delete_hlc));
    if !lost {
        return Vec::new();
    }
    columns
        .iter()
        .zip(shipped)
        .filter(|(_, hlc)| hlc.is_some())
        .map(|(column, _)| *column)
        .collect()
}
