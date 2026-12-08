//! The canonical row key: the primary-key values of a row as a JSON object
//! in schema-declaration order. The scanner ships it as `row_pks`, and the
//! signature of a column covers it, so everything that signs a column must
//! build it the same way.

use serde_json::Value as JsonValue;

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
