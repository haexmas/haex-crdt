//! A delete that loses to a newer write of its row.
//!
//! Both sides of the conflict must reach the same verdict from the HLCs that
//! actually travel. The peer that deleted the row brings it back once a
//! column change newer than the delete arrives (the insert-site shadow
//! check). The peer that holds the row therefore keeps it only if a column
//! it would ship is newer than the delete ([`newest_shipped_hlc`]): the
//! row-level HLC also moves on an update that changes no value, and such an
//! update ships nothing that could bring the row back over there.

use serde_json::Value as JsonValue;

use crate::crdt::hlc::hlc_max;
use crate::crdt::scanner::partition_columns;
use crate::crdt::trigger::ColumnInfo;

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
