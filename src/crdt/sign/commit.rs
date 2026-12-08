//! Signing a deferred transaction's pending columns before `COMMIT`.

use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::column_sig_preimage_from_parts;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN};
use crate::crdt::scanner::row_key::row_key_filter;
use crate::crdt::sign::pending::{PendingColumn, PendingRow, SigningState};
use crate::crdt::sign::udf::empty_signature;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::convert_value_ref_to_json;
use crate::db::core::value::encode_hex;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// Signs every column the current transaction stamped and has not signed
/// yet, and forgets them.
///
/// Reads the pending columns' values and HLCs as their rows hold them now,
/// has the provider sign all of them in one call (research R3), and merges
/// the signatures into each row's signature map with one `UPDATE` per row.
/// The signature column is not tracked, so the `UPDATE` fires no CRDT
/// trigger. A row the transaction deleted after stamping it is skipped.
/// Does nothing when nothing is pending.
pub(crate) fn sign_pending(
    conn: &Connection,
    context: &ConnectionContext,
    provider: &dyn SignatureProvider,
) -> Result<()> {
    sign_rows(conn, provider, context.take_pending())
}

/// One row whose pending columns were read: where to write, and which
/// columns, in the order of their preimages.
struct RowToSign {
    table: String,
    where_clause: String,
    pk_params: Vec<SqlValue>,
    columns: Vec<String>,
}

/// Signs `columns` as their rows hold them now; see [`sign_pending`].
pub(crate) fn sign_stored_columns(
    conn: &Connection,
    provider: &dyn SignatureProvider,
    columns: impl IntoIterator<Item = PendingColumn>,
) -> Result<()> {
    let mut state = SigningState::default();
    for column in columns {
        state.record(column);
    }
    sign_rows(conn, provider, state.take())
}

/// Reads every pending row, signs all their columns with one provider
/// call and writes the signatures.
fn sign_rows(
    conn: &Connection,
    provider: &dyn SignatureProvider,
    pending: Vec<PendingRow>,
) -> Result<()> {
    let mut rows = Vec::with_capacity(pending.len());
    let mut preimages = Vec::new();
    for row in pending {
        if let Some(row) = read_row(conn, row, &mut preimages)? {
            rows.push(row);
        }
    }
    if preimages.is_empty() {
        return Ok(());
    }

    let signatures = provider.sign_columns(&preimages)?;
    if signatures.len() != preimages.len() {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "signature provider returned {} signatures for {} columns",
                signatures.len(),
                preimages.len()
            ),
        }
        .into());
    }
    let mut signatures = signatures.into_iter();
    for row in rows {
        let mut patch = Map::new();
        for column in &row.columns {
            let signature = signatures.next().unwrap_or_default();
            if signature.is_empty() {
                return Err(empty_signature(&row.table, column).into());
            }
            patch.insert(column.clone(), JsonValue::String(encode_hex(&signature)));
        }
        write_signatures(conn, &row, JsonValue::Object(patch).to_string())?;
    }
    Ok(())
}

/// Reads the pending columns of one row as it holds them now and appends
/// their preimages. `None` for a row the transaction deleted.
fn read_row(
    conn: &Connection,
    pending: PendingRow,
    preimages: &mut Vec<Vec<u8>>,
) -> Result<Option<RowToSign>> {
    let PendingRow {
        table,
        row_key,
        pk,
        hlc,
        columns,
    } = pending;
    let (where_clause, pk_params) = match pk {
        Some(pk) => {
            let clause = pk
                .iter()
                .map(|(name, _)| format!("{} = ?", quote(name)))
                .collect::<Vec<_>>()
                .join(" AND ");
            (clause, pk.into_iter().map(|(_, value)| value).collect())
        }
        None => row_key_filter(&table, &row_key)?,
    };
    let mut selected: Vec<String> = columns.iter().map(|c| quote(c)).collect();
    if hlc.is_none() {
        selected.push(quote(COLUMN_HLCS_COLUMN));
    }
    let select = format!(
        "SELECT {} FROM {} WHERE {where_clause}",
        selected.join(", "),
        quote(&table)
    );
    let mut stmt = conn.prepare_cached(&select).map_err(DatabaseError::from)?;
    let mut found = stmt
        .query(rusqlite::params_from_iter(pk_params.iter()))
        .map_err(DatabaseError::from)?;
    let Some(row) = found.next().map_err(DatabaseError::from)? else {
        return Ok(None);
    };
    let hlcs: Map<String, JsonValue> = match hlc {
        Some(_) => Map::new(),
        None => {
            let raw: Option<String> = row.get(columns.len()).map_err(DatabaseError::from)?;
            match raw {
                Some(raw) => serde_json::from_str(&raw).map_err(|source| {
                    DatabaseError::SerializationError {
                        context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table}'"),
                        source,
                    }
                })?,
                None => Map::new(),
            }
        }
    };
    for (i, column) in columns.iter().enumerate() {
        let value = convert_value_ref_to_json(row.get_ref(i).map_err(DatabaseError::from)?)?;
        let stamped = match &hlc {
            Some(hlc) => Some(hlc.as_str()),
            None => hlcs.get(column).and_then(JsonValue::as_str),
        };
        let Some(stamped) = stamped else {
            return Err(DatabaseError::ValidationError {
                reason: format!("column '{table}'.'{column}' was stamped without an HLC"),
            }
            .into());
        };
        preimages.push(column_sig_preimage_from_parts(
            &table, &row_key, column, stamped, &value,
        ));
    }
    Ok(Some(RowToSign {
        table,
        where_clause,
        pk_params,
        columns,
    }))
}

/// Merges `patch` into the signature map of `row`.
fn write_signatures(conn: &Connection, row: &RowToSign, patch: String) -> Result<()> {
    let update = format!(
        "UPDATE {} SET \"{COLUMN_SIGS_COLUMN}\" = \
         json_patch(COALESCE(\"{COLUMN_SIGS_COLUMN}\", '{{}}'), ?) WHERE {}",
        quote(&row.table),
        row.where_clause
    );
    let mut params: Vec<SqlValue> = Vec::with_capacity(1 + row.pk_params.len());
    params.push(SqlValue::Text(patch));
    params.extend(row.pk_params.iter().cloned());
    conn.prepare_cached(&update)
        .and_then(|mut stmt| stmt.execute(rusqlite::params_from_iter(params.iter())))
        .map_err(DatabaseError::from)?;
    Ok(())
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
