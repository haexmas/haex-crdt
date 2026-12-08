//! The canonical row key: the primary-key values of a row as a JSON object
//! in schema-declaration order. The scanner ships it as `row_pks`, and the
//! signature of a column covers it, so everything that signs a column must
//! build it the same way.

use serde_json::Value as JsonValue;

use crate::crdt::apply::build_pk_where_from_map;
use crate::db::core::value::ValueConverter;
use crate::db::error::DatabaseError;

/// Builds the canonical row key from `(column, value)` pairs in schema
/// declaration order.
///
/// `serde_json::Map` cannot be used: without the `preserve_order` feature it
/// is a `BTreeMap` and sorts keys alphabetically, which breaks composite-key
/// equality against keys built in schema order. The JSON string is
/// therefore written out explicitly.
pub(crate) fn row_key_json<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a JsonValue)>,
) -> Result<String, DatabaseError> {
    let mut json = String::from("{");
    for (index, (column, value)) in pairs.into_iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        let key =
            serde_json::to_string(column).map_err(|source| DatabaseError::SerializationError {
                context: format!("pk column name '{column}'"),
                source,
            })?;
        let value =
            serde_json::to_string(value).map_err(|source| DatabaseError::SerializationError {
                context: format!("pk column value for '{column}'"),
                source,
            })?;
        json.push_str(&key);
        json.push(':');
        json.push_str(&value);
    }
    json.push('}');
    Ok(json)
}

/// The `WHERE` clause, and its parameters, that select the row `row_key` of
/// `table`. A key that is no JSON object of non-NULL values under safe
/// column names is an error.
pub(crate) fn row_key_filter(
    table: &str,
    row_key: &str,
) -> Result<(String, Vec<rusqlite::types::Value>), DatabaseError> {
    let invalid = || DatabaseError::ValidationError {
        reason: format!("unusable row key {row_key} for '{table}'"),
    };
    let pks: serde_json::Map<String, JsonValue> =
        serde_json::from_str(row_key).map_err(|_| invalid())?;
    let (clause, values) = build_pk_where_from_map(&pks).ok_or_else(invalid)?;
    let params = values
        .iter()
        .map(ValueConverter::json_to_rusqlite_value)
        .collect::<Result<Vec<_>, _>>()?;
    Ok((clause, params))
}
