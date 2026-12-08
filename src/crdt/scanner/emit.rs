//! Per-row change emission for [`super::scan_table_for_local_changes`].
//!
//! Split out of `mod.rs` to keep both files inside the repo's file-size
//! cap; it holds the row-level half of the scan — value decoding, the
//! canonical PK JSON encoding, and the per-column HLC comparison.

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{hlc_is_from_node, hlc_is_newer};
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::ColumnInfo;
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;
use serde_json::Value as JsonValue;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Per-row column-change emitter. Reads column values from `row`, builds
/// the canonical PK JSON in schema-declaration order, applies the
/// `row_pks_filter` allow-list if any, then for each data column emits a
/// change when its HLC ([`shipped_hlc`]) is strictly newer than
/// `after_hlc` and — if `origin_node_filter` is set — was written by this
/// node.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_row_changes(
    row: &rusqlite::Row<'_>,
    select_columns: &[&str],
    pk_columns: &[&ColumnInfo],
    data_columns: &[&ColumnInfo],
    table_name: &str,
    after_hlc: Option<&str>,
    device_id: &str,
    origin_node_filter: Option<Uuid>,
    row_pks_filter: Option<&HashSet<String>>,
    out: &mut Vec<ColumnChange>,
) -> Result<(), DatabaseError> {
    let mut row_map: HashMap<&str, JsonValue> = HashMap::new();
    for (i, col_name) in select_columns.iter().enumerate() {
        let value_ref = row.get_ref(i)?;
        let json_val = convert_value_ref_to_json(value_ref)?;
        row_map.insert(col_name, json_val);
    }

    // Canonical PK JSON in schema-declaration order. We cannot use
    // `serde_json::Map` here — without the `preserve_order` feature it is
    // a `BTreeMap` and sorts keys alphabetically, which silently breaks
    // composite-PK equality against register-side JSON built in schema
    // order. Construct the JSON string explicitly instead.
    let mut pk_json = String::from("{");
    let mut first = true;
    for pk in pk_columns {
        let val = row_map
            .get(pk.name.as_str())
            .cloned()
            .unwrap_or(JsonValue::Null);
        if !first {
            pk_json.push(',');
        }
        first = false;
        let key_json = serde_json::to_string(&pk.name).map_err(|source| {
            DatabaseError::SerializationError {
                context: format!("pk column name '{}'", pk.name),
                source,
            }
        })?;
        let val_json =
            serde_json::to_string(&val).map_err(|source| DatabaseError::SerializationError {
                context: format!("pk column value for '{}'", pk.name),
                source,
            })?;
        pk_json.push_str(&key_json);
        pk_json.push(':');
        pk_json.push_str(&val_json);
    }
    pk_json.push('}');

    if let Some(wanted) = row_pks_filter {
        if !wanted.contains(&pk_json) {
            return Ok(());
        }
    }

    // A corrupt map must not read as empty: every column would then fall
    // back to the row HLC and could overwrite newer values on the peers.
    let column_hlcs: HashMap<String, String> = match row_map.get(COLUMN_HLCS_COLUMN) {
        Some(JsonValue::String(s)) => {
            serde_json::from_str(s).map_err(|source| DatabaseError::SerializationError {
                context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table_name}'"),
                source,
            })?
        }
        _ => HashMap::new(),
    };
    // An apply policy may own the signature column with its own encoding
    // (`SignatureWrite::Keep`), so anything but a JSON object ships no sig.
    let column_sigs_map: serde_json::Map<String, JsonValue> = row_map
        .get(COLUMN_SIGS_COLUMN)
        .and_then(JsonValue::as_str)
        .and_then(|raw| serde_json::from_str::<JsonValue>(raw).ok())
        .and_then(|v| match v {
            JsonValue::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let row_hlc = match row_map.get(HLC_TIMESTAMP_COLUMN) {
        Some(JsonValue::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    };

    for col in data_columns {
        let own_hlc = column_hlcs.get(&col.name).map(String::as_str);
        let Some(hlc_to_use) = shipped_hlc(own_hlc, row_hlc, column_hlcs.is_empty()) else {
            continue;
        };

        let passes_hlc = match after_hlc {
            Some(threshold) => hlc_is_newer(hlc_to_use, threshold),
            None => true,
        };
        let passes_origin = match origin_node_filter {
            Some(our_node) => hlc_is_from_node(hlc_to_use, &our_node),
            None => true,
        };

        if passes_hlc && passes_origin {
            let value = row_map
                .get(col.name.as_str())
                .cloned()
                .unwrap_or(JsonValue::Null);
            let sig = column_sigs_map.get(&col.name).cloned();

            out.push(ColumnChange {
                table_name: table_name.to_string(),
                row_pks: pk_json.clone(),
                column_name: col.name.clone(),
                hlc_timestamp: hlc_to_use.to_string(),
                value,
                device_id: device_id.to_string(),
                sig,
            });
        }
    }

    Ok(())
}

/// The HLC a scan ships a column under, from the column's own HLC
/// `own_hlc` and the row-level `row_hlc`; `None` if it ships none.
///
/// A row whose column-HLC map holds entries ships a column only under the
/// column's own HLC. A column without an entry there was never written on
/// this store: the row arrived in parts and the rest is still on its way,
/// or a newer write brought only some columns of a row deleted here back.
/// Its value describes nothing, and the row-level HLC, which a write of any
/// other column moves, would ship it as a write of this store and override
/// the peers' real value. A row whose map is missing or empty (written
/// before column HLCs, or past the triggers) has nothing else to go by, so
/// each column falls back to the row-level HLC. An empty HLC counts as
/// absent.
pub(crate) fn shipped_hlc<'a>(
    own_hlc: Option<&'a str>,
    row_hlc: Option<&'a str>,
    map_is_empty: bool,
) -> Option<&'a str> {
    let present = |hlc: Option<&'a str>| hlc.filter(|h| !h.is_empty());
    if map_is_empty {
        present(row_hlc)
    } else {
        present(own_hlc)
    }
}
