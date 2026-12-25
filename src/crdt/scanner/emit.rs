//! Per-row change emission for [`super::scan_table_for_local_changes`].
//!
//! Split out of `mod.rs` to keep both files inside the repo's file-size
//! cap; it holds the row-level half of the scan — value decoding, the
//! canonical row key ([`super::row_key`]), and the per-column HLC
//! comparison.

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{hlc_is_from_node, hlc_is_newer};
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::sign::SIGNATURE_TO_COME;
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
    let Some(stored) =
        StoredRow::read(row, select_columns, pk_columns, table_name, row_pks_filter)?
    else {
        return Ok(());
    };

    for col in data_columns {
        let Some(hlc_to_use) = stored.shipped_hlc(&col.name) else {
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
            out.push(stored.change(&col.name, hlc_to_use, device_id, None)?);
        }
    }

    Ok(())
}

/// A row as the scan read it: its values, canonical key, column HLCs and
/// signatures.
pub(super) struct StoredRow<'a> {
    table_name: &'a str,
    values: HashMap<&'a str, JsonValue>,
    row_key: String,
    column_hlcs: HashMap<String, String>,
    signatures: serde_json::Map<String, JsonValue>,
    row_hlc: Option<String>,
}

impl<'a> StoredRow<'a> {
    /// Reads `row`, selected as `select_columns`. `None` when its key is
    /// not in `row_pks_filter`; the HLC and signature maps are parsed only
    /// for a row that passes.
    pub(super) fn read(
        row: &rusqlite::Row<'_>,
        select_columns: &[&'a str],
        pk_columns: &[&ColumnInfo],
        table_name: &'a str,
        row_pks_filter: Option<&HashSet<String>>,
    ) -> Result<Option<Self>, DatabaseError> {
        let mut values: HashMap<&'a str, JsonValue> = HashMap::new();
        for (i, col_name) in select_columns.iter().enumerate() {
            let value_ref = row.get_ref(i)?;
            values.insert(col_name, convert_value_ref_to_json(value_ref)?);
        }

        let null = JsonValue::Null;
        let row_key = row_key_json(pk_columns.iter().map(|pk| {
            let value = values.get(pk.name.as_str()).unwrap_or(&null);
            (pk.name.as_str(), value)
        }))?;

        if let Some(wanted) = row_pks_filter {
            if !wanted.contains(&row_key) {
                return Ok(None);
            }
        }

        // A corrupt map must not read as empty: every column would then fall
        // back to the row HLC and could overwrite newer values on the peers.
        let column_hlcs: HashMap<String, String> = match values.get(COLUMN_HLCS_COLUMN) {
            Some(JsonValue::String(s)) => {
                serde_json::from_str(s).map_err(|source| DatabaseError::SerializationError {
                    context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table_name}'"),
                    source,
                })?
            }
            _ => HashMap::new(),
        };
        // Only the crate's map (a JSON object, column to signature) holds a
        // signature this scan can ship. A column without an entry, also one
        // an apply policy kept with `SignatureWrite::Keep`, fails the scan
        // in `change` (FR-004).
        let signatures: serde_json::Map<String, JsonValue> = values
            .get(COLUMN_SIGS_COLUMN)
            .and_then(JsonValue::as_str)
            .and_then(|raw| serde_json::from_str::<JsonValue>(raw).ok())
            .and_then(|v| match v {
                JsonValue::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();

        let row_hlc = match values.get(HLC_TIMESTAMP_COLUMN) {
            Some(JsonValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };

        Ok(Some(Self {
            table_name,
            values,
            row_key,
            column_hlcs,
            signatures,
            row_hlc,
        }))
    }

    /// The HLC `column` ships under; see [`shipped_hlc`].
    pub(super) fn shipped_hlc(&self, column: &str) -> Option<&str> {
        shipped_hlc(
            self.column_hlcs.get(column).map(String::as_str),
            self.row_hlc.as_deref(),
            self.column_hlcs.is_empty(),
        )
    }

    /// The change that ships `column` under `hlc`, delivered at
    /// `delivered_at` when it is a resend. A column without a signature
    /// fails: nothing unsigned leaves the store (FR-004).
    pub(super) fn change(
        &self,
        column: &str,
        hlc: &str,
        device_id: &str,
        delivered_at: Option<String>,
    ) -> Result<ColumnChange, DatabaseError> {
        let sig = match self.signatures.get(column) {
            Some(sig) if !sig.is_null() && sig.as_str() != Some(SIGNATURE_TO_COME) => sig.clone(),
            _ => {
                return Err(DatabaseError::UnsignedColumn {
                    table: self.table_name.to_string(),
                    row_pks: self.row_key.clone(),
                    column: column.to_string(),
                })
            }
        };
        Ok(ColumnChange {
            table_name: self.table_name.to_string(),
            row_pks: self.row_key.clone(),
            column_name: column.to_string(),
            hlc_timestamp: hlc.to_string(),
            value: self.values.get(column).cloned().unwrap_or(JsonValue::Null),
            device_id: device_id.to_string(),
            sig: Some(sig),
            delivered_at,
        })
    }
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
