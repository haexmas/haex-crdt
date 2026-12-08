//! The crate's own column signatures: the provider's bytes for each
//! column's signed data, stored as lowercase hex in the row's signature map.

use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::column_sig_preimage_from_parts;
use crate::crdt::sign::udf::empty_signature;
use crate::db::core::value::encode_hex;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// One column to sign: its name, the HLC it carries and its value.
pub(crate) struct ColumnToSign<'a> {
    pub column: &'a str,
    pub hlc: &'a str,
    pub value: &'a JsonValue,
}

/// Signs `columns` of the row `row_key` of `table` with one call to
/// [`SignatureProvider::sign_columns`] and returns the signature map entries,
/// column name to hex signature. A provider that returns a different number
/// of signatures than it was given, or an empty signature, is an error
/// (FR-003).
pub(crate) fn sign_columns_json(
    provider: &dyn SignatureProvider,
    table: &str,
    row_key: &str,
    columns: &[ColumnToSign<'_>],
) -> Result<Map<String, JsonValue>> {
    if columns.is_empty() {
        return Ok(Map::new());
    }
    let preimages: Vec<Vec<u8>> = columns
        .iter()
        .map(|c| column_sig_preimage_from_parts(table, row_key, c.column, c.hlc, c.value))
        .collect();
    let signatures = provider.sign_columns(&preimages)?;
    if signatures.len() != columns.len() {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "signature provider returned {} signatures for {} columns of '{table}'",
                signatures.len(),
                columns.len()
            ),
        }
        .into());
    }
    let mut map = Map::new();
    for (column, signature) in columns.iter().zip(signatures) {
        if signature.is_empty() {
            return Err(empty_signature(table, column.column).into());
        }
        map.insert(
            column.column.to_string(),
            JsonValue::String(encode_hex(&signature)),
        );
    }
    Ok(map)
}
