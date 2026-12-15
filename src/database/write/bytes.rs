//! The byte accounting of [`crate::DatabaseConfig::max_transaction_bytes`].

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::ToSql;

/// The canonical byte accounting for [`crate::DatabaseConfig::max_transaction_bytes`]:
/// the sum of the stored sizes of all bind parameters — text and BLOB length,
/// 8 bytes for an integer or real, 0 for NULL. SQL text, column names and HLC
/// metadata do not count. A consumer that applies a transaction group from
/// elsewhere measures it with the same function, so local writes and
/// received groups are checked against the same size. Output that cannot be
/// measured counts as over any limit.
pub fn serialized_parameter_bytes(params: &[&dyn ToSql]) -> rusqlite::Result<usize> {
    params.iter().try_fold(0usize, |total, param| {
        Ok(total.saturating_add(param_bytes(*param)?))
    })
}

fn param_bytes(param: &dyn ToSql) -> rusqlite::Result<usize> {
    Ok(match param.to_sql()? {
        ToSqlOutput::Borrowed(value) => value_bytes(value),
        ToSqlOutput::Owned(value) => value_bytes(ValueRef::from(&value)),
        _ => usize::MAX,
    })
}

/// Returns the payload size used for transaction accounting: zero for NULL,
/// eight bytes for numbers, and the byte length for text and BLOB values.
fn value_bytes(value: ValueRef<'_>) -> usize {
    match value {
        ValueRef::Null => 0,
        ValueRef::Integer(_) | ValueRef::Real(_) => 8,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.len(),
    }
}
