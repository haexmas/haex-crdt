//! Canonical byte preimage for column signatures.
//!
//! Both the local sign-on-write path and the remote verify path must feed
//! identical bytes into the [`SignatureProvider`](crate::SignatureProvider)
//! — otherwise every signature fails to verify. This module owns that byte
//! layout so consumers on either side can produce the same preimage from
//! the same [`ColumnChange`] fields.
//!
//! # Format
//!
//! Length-prefixed concatenation of the five signed fields, in fixed order:
//!
//! ```text
//! [u32 len][table_name bytes]
//! [u32 len][row_pks bytes]
//! [u32 len][column_name bytes]
//! [u32 len][hlc_timestamp bytes]
//! [u32 len][value bytes]                // canonical JSON of `value`
//! ```
//!
//! Length prefixes are big-endian `u32`. Canonical JSON for `value` recursively
//! sorts object keys before serialization, independent of `serde_json`'s map
//! implementation or feature configuration.
//!
//! Rationale for length-prefixing (vs. a delimiter): field payloads may
//! contain arbitrary bytes including delimiter candidates. Prefixes make the
//! preimage parseable and unambiguous for future re-verification.

use serde_json::Value as JsonValue;

use crate::crdt::scanner::ColumnChange;

/// Build the canonical signature preimage for `change` — the byte sequence
/// the provider signs on the local side and verifies on the remote side.
pub fn column_sig_preimage(change: &ColumnChange) -> Vec<u8> {
    let value = canonicalize_json(&change.value);
    let value_bytes = serde_json::to_vec(&value).unwrap_or_default();
    length_prefixed([
        change.table_name.as_bytes(),
        change.row_pks.as_bytes(),
        change.column_name.as_bytes(),
        change.hlc_timestamp.as_bytes(),
        &value_bytes,
    ])
}

/// Recursively sort JSON object keys so signatures do not depend on map
/// insertion order or on the enabled `serde_json` features. Negative zero
/// becomes zero.
pub(crate) fn canonicalize_json(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            let mut canonical = serde_json::Map::new();
            for key in keys {
                canonical.insert(key.clone(), canonicalize_json(&object[key]));
            }
            JsonValue::Object(canonical)
        }
        JsonValue::Array(values) => {
            JsonValue::Array(values.iter().map(canonicalize_json).collect())
        }
        JsonValue::Number(number) if number.is_f64() && number.as_f64() == Some(0.0) => {
            JsonValue::from(0.0)
        }
        scalar => scalar.clone(),
    }
}

/// The preimage of a value under the spelling `value_json`, taken as it is.
/// Earlier versions signed negative zero with its sign.
pub(crate) fn spelled_sig_preimage(
    table_name: &str,
    row_pks: &str,
    column_name: &str,
    hlc_timestamp: &str,
    value_json: &str,
) -> Vec<u8> {
    length_prefixed([
        table_name.as_bytes(),
        row_pks.as_bytes(),
        column_name.as_bytes(),
        hlc_timestamp.as_bytes(),
        value_json.as_bytes(),
    ])
}

fn length_prefixed(parts: [&[u8]; 5]) -> Vec<u8> {
    let total = parts.iter().map(|p| 4 + p.len()).sum();
    let mut buf = Vec::with_capacity(total);
    for part in parts {
        buf.extend_from_slice(&(part.len() as u32).to_be_bytes());
        buf.extend_from_slice(part);
    }
    buf
}

/// Convenience: build the preimage from the individual fields, without
/// requiring a `ColumnChange` value. Local sign-on-write callers hold the
/// fields separately and don't want to construct a scanner record just to
/// sign one column.
pub fn column_sig_preimage_from_parts(
    table_name: &str,
    row_pks: &str,
    column_name: &str,
    hlc_timestamp: &str,
    value: &JsonValue,
) -> Vec<u8> {
    let canonical_value = canonicalize_json(value);
    let value_bytes = serde_json::to_vec(&canonical_value).unwrap_or_default();
    length_prefixed([
        table_name.as_bytes(),
        row_pks.as_bytes(),
        column_name.as_bytes(),
        hlc_timestamp.as_bytes(),
        &value_bytes,
    ])
}

#[cfg(test)]
mod tests;
