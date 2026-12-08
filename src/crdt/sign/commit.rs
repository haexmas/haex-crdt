//! Signing a deferred transaction's pending columns before `COMMIT`.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::build_pk_where_from_map;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN};
use crate::crdt::sign::json::{sign_columns_json, ColumnToSign};
use crate::crdt::sign::pending::PendingColumn;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::convert_value_ref_to_json;
use crate::db::core::value::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// Signs every column the current transaction stamped and has not signed
/// yet, and forgets them.
///
/// Per row it reads the pending columns' values and HLCs as they stand
/// now, has the provider sign them in one call, and merges the signatures
/// into the row's signature map with one `UPDATE`. The signature column is
/// not tracked, so the `UPDATE` fires no CRDT trigger. A row the
/// transaction deleted after stamping it is skipped. Does nothing when
/// nothing is pending.
pub(crate) fn sign_pending(
    conn: &Connection,
    context: &ConnectionContext,
    provider: &dyn SignatureProvider,
) -> Result<()> {
    sign_stored_columns(conn, provider, context.take_pending())
}

/// Signs `columns` as their rows hold them now, one provider call and one
/// `UPDATE` per row; see [`sign_pending`].
pub(crate) fn sign_stored_columns(
    conn: &Connection,
    provider: &dyn SignatureProvider,
    columns: impl IntoIterator<Item = PendingColumn>,
) -> Result<()> {
    let mut rows: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for pending in columns {
        rows.entry((pending.table, pending.row_key))
            .or_default()
            .push(pending.column);
    }
    for ((table, row_key), columns) in rows {
        sign_row(conn, provider, &table, &row_key, &columns)?;
    }
    Ok(())
}

fn sign_row(
    conn: &Connection,
    provider: &dyn SignatureProvider,
    table: &str,
    row_key: &str,
    columns: &[String],
) -> Result<()> {
    let (where_clause, pk_params) = row_filter(table, row_key)?;
    let select = format!(
        "SELECT {}, \"{COLUMN_HLCS_COLUMN}\" FROM {} WHERE {where_clause}",
        columns
            .iter()
            .map(|c| quote(c))
            .collect::<Vec<_>>()
            .join(", "),
        quote(table)
    );
    let mut stmt = conn.prepare(&select).map_err(DatabaseError::from)?;
    let mut found = stmt
        .query(rusqlite::params_from_iter(pk_params.iter()))
        .map_err(DatabaseError::from)?;
    let Some(row) = found.next().map_err(DatabaseError::from)? else {
        return Ok(());
    };
    let mut values = Vec::with_capacity(columns.len());
    for i in 0..columns.len() {
        values.push(convert_value_ref_to_json(
            row.get_ref(i).map_err(DatabaseError::from)?,
        )?);
    }
    let hlcs_raw: Option<String> = row.get(columns.len()).map_err(DatabaseError::from)?;
    let hlcs: Map<String, JsonValue> = match hlcs_raw {
        Some(raw) => {
            serde_json::from_str(&raw).map_err(|source| DatabaseError::SerializationError {
                context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table}'"),
                source,
            })?
        }
        None => Map::new(),
    };
    drop(found);

    let mut to_sign = Vec::with_capacity(columns.len());
    for (column, value) in columns.iter().zip(&values) {
        let Some(hlc) = hlcs.get(column).and_then(JsonValue::as_str) else {
            return Err(DatabaseError::ValidationError {
                reason: format!("column '{table}'.'{column}' was stamped without an HLC"),
            }
            .into());
        };
        to_sign.push(ColumnToSign {
            column: column.as_str(),
            hlc,
            value,
        });
    }
    let signatures = sign_columns_json(provider, table, row_key, &to_sign)?;
    let patch = JsonValue::Object(signatures).to_string();

    let update = format!(
        "UPDATE {} SET \"{COLUMN_SIGS_COLUMN}\" = \
         json_patch(COALESCE(\"{COLUMN_SIGS_COLUMN}\", '{{}}'), ?) WHERE {where_clause}",
        quote(table)
    );
    let mut params: Vec<rusqlite::types::Value> = Vec::with_capacity(1 + pk_params.len());
    params.push(rusqlite::types::Value::Text(patch));
    params.extend(pk_params);
    conn.execute(&update, rusqlite::params_from_iter(params.iter()))
        .map_err(DatabaseError::from)?;
    Ok(())
}

/// The `WHERE` clause and its parameters that select the row `row_key`.
fn row_filter(table: &str, row_key: &str) -> Result<(String, Vec<rusqlite::types::Value>)> {
    let invalid = || DatabaseError::ValidationError {
        reason: format!("pending column of '{table}' has an unusable row key {row_key}"),
    };
    let pks: Map<String, JsonValue> = serde_json::from_str(row_key).map_err(|_| invalid())?;
    let (clause, values) = build_pk_where_from_map(&pks).ok_or_else(invalid)?;
    let params = values
        .iter()
        .map(ValueConverter::json_to_rusqlite_value)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((clause, params))
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
