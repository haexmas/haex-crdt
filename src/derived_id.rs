//! Row ids derived from a natural key (spec 005).
//!
//! A synced table's key is one id column. A row that every store may create
//! under the same natural key needs the same id on every store, or two
//! stores that create it concurrently collide on the natural key's `UNIQUE`
//! index. [`derived_id`] gives that id in Rust; the SQL function
//! `crdt_derived_id(namespace, value, ...)` gives the same id on every
//! connection the crate opens, migrations included.

use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::{Value, ValueRef};
use rusqlite::Connection;
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::crdt::columns::DERIVED_ID_FUNCTION_NAME;
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// The id of the natural key `values` under `namespace`: the name-based
/// UUID (version 5) of the namespace and the compact JSON array of the
/// values, each spelled as the crate spells a value everywhere (a BLOB as
/// `{"$blob_hex": ...}`). The text `'1'` and the integer `1` give different
/// ids, and so do `('ab', 'c')` and `('a', 'bc')`.
///
/// The SQL function `crdt_derived_id(namespace, value, ...)` returns the
/// same id as lowercase hyphenated text. The id keeps the natural key out of
/// plain text, but whoever can guess a natural key can check the guess
/// against its id.
///
/// No values, and a value JSON cannot carry (a REAL that is NaN or
/// infinite, TEXT that is not UTF-8), are an error.
pub fn derived_id(namespace: &Uuid, values: &[Value]) -> Result<Uuid> {
    derive(namespace, values.iter().map(ValueRef::from))
}

fn derive<'a>(
    namespace: &Uuid,
    values: impl ExactSizeIterator<Item = ValueRef<'a>>,
) -> Result<Uuid> {
    if values.len() == 0 {
        return Err(DatabaseError::ValidationError {
            reason: "a derived id needs at least one value".to_string(),
        }
        .into());
    }
    let spelled = values
        .map(convert_value_ref_to_json)
        .collect::<std::result::Result<Vec<JsonValue>, _>>()?;
    let name =
        serde_json::to_vec(&spelled).map_err(|source| DatabaseError::SerializationError {
            context: "the values of a derived id".to_string(),
            source,
        })?;
    Ok(Uuid::new_v5(namespace, &name))
}

/// Registers `crdt_derived_id(namespace, value, ...)` on `conn`.
/// Deterministic, so an index, a generated column or a `CHECK` may use it;
/// `INNOCUOUS`, so a trigger or view may call it under `trusted_schema=OFF`.
pub fn register_derived_id_udf(conn: &Connection) -> std::result::Result<(), DatabaseError> {
    conn.create_scalar_function(
        DERIVED_ID_FUNCTION_NAME,
        -1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| sql_derived_id(ctx).map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e))),
    )
    .map_err(|source| DatabaseError::SqliteStep {
        step: format!("register {DERIVED_ID_FUNCTION_NAME} function"),
        source,
    })
}

fn sql_derived_id(ctx: &Context<'_>) -> Result<String> {
    let namespace = match ctx.len() {
        0 => None,
        _ => match ctx.get_raw(0) {
            ValueRef::Text(text) => std::str::from_utf8(text)
                .ok()
                .and_then(|t| Uuid::parse_str(t).ok()),
            _ => None,
        },
    }
    .ok_or_else(|| DatabaseError::ValidationError {
        reason: format!("{DERIVED_ID_FUNCTION_NAME} needs a UUID as its first argument"),
    })?;
    let id = derive(&namespace, (1..ctx.len()).map(|i| ctx.get_raw(i)))?;
    Ok(id.hyphenated().to_string())
}

#[cfg(test)]
mod tests;
