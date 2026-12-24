//! Signing a deferred transaction's pending columns before `COMMIT`.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::column_sig_preimage_from_parts;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_FUNCTION_NAME};
use crate::crdt::scanner::row_key::row_key_filter;
use crate::crdt::sign::pending::{PendingColumn, PendingRow, SigningState};
use crate::crdt::sign::udf::empty_signature;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::convert_value_ref_to_json;
use crate::db::core::value::push_hex;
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

/// Ends the journal of a failed statement: takes back what it stamped, except
/// the columns their rows still hold under the transaction's HLC. An error
/// does not say that SQLite undid the statement: `OR FAIL` keeps the rows
/// before the failing one, and a row mapper can fail after a `RETURNING`
/// write made all its changes.
pub(crate) fn keep_persisted_stamps(conn: &Connection, context: &ConnectionContext) -> Result<()> {
    let mut stamped = context.undo_statement_signing();
    if stamped.is_empty() {
        return Ok(());
    }
    let clock: Option<String> = conn
        .query_row(&format!("SELECT {HLC_FUNCTION_NAME}()"), [], |row| {
            row.get(0)
        })
        .map_err(DatabaseError::from)?;
    let mut sql = SqlTexts::default();
    for row in &mut stamped {
        let (where_clause, pk_params) = row_filter(&row.table, &row.row_key, row.pk.as_deref())?;
        let select = sql.select(&row.table, &where_clause, &[]);
        let raw: Option<Option<String>> = conn
            .prepare_cached(select)
            .and_then(|mut stmt| {
                stmt.query_row(rusqlite::params_from_iter(pk_params.iter()), |found| {
                    found.get(0)
                })
                .optional()
            })
            .map_err(DatabaseError::from)?;
        let hlcs = column_hlcs(&row.table, raw.flatten())?;
        row.columns
            .retain(|column| hlcs.get(column).and_then(JsonValue::as_str) == clock.as_deref());
    }
    stamped.retain(|row| !row.columns.is_empty());
    context.restore_stamps(stamped);
    Ok(())
}

/// The `WHERE` clause and parameters that select a pending row.
fn row_filter(
    table: &str,
    row_key: &str,
    pk: Option<&[(String, SqlValue)]>,
) -> Result<(String, Vec<SqlValue>)> {
    let Some(pk) = pk else {
        return Ok(row_key_filter(table, row_key)?);
    };
    let clause = pk
        .iter()
        .map(|(name, _)| format!("{} = ?", quote(name)))
        .collect::<Vec<_>>()
        .join(" AND ");
    Ok((clause, pk.iter().map(|(_, value)| value.clone()).collect()))
}

/// The column-HLC map of a row of `table` as stored.
fn column_hlcs(table: &str, raw: Option<String>) -> Result<Map<String, JsonValue>> {
    let Some(raw) = raw else {
        return Ok(Map::new());
    };
    Ok(
        serde_json::from_str(&raw).map_err(|source| DatabaseError::SerializationError {
            context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table}'"),
            source,
        })?,
    )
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
    let mut sql = SqlTexts::default();
    for row in pending {
        if let Some(row) = read_row(conn, &mut sql, row, &mut preimages)? {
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
        let mut patch = String::with_capacity(2 + row.columns.len() * 160);
        patch.push('{');
        for (i, column) in row.columns.iter().enumerate() {
            let signature = signatures.next().unwrap_or_default();
            if signature.is_empty() {
                return Err(empty_signature(&row.table, column).into());
            }
            if i > 0 {
                patch.push(',');
            }
            push_json_string(&mut patch, column);
            patch.push_str(":\"");
            push_hex(&mut patch, &signature);
            patch.push('"');
        }
        patch.push('}');
        write_signatures(conn, &mut sql, &row, patch)?;
    }
    Ok(())
}

/// The SQL texts of a commit's signing, built once per table, key and
/// column set instead of once per row.
#[derive(Default)]
struct SqlTexts {
    /// table → `WHERE` clause → columns → `SELECT`.
    select: HashMap<String, HashMap<String, HashMap<Vec<String>, String>>>,
    /// table → `WHERE` clause → `UPDATE`.
    update: HashMap<String, HashMap<String, String>>,
}

impl SqlTexts {
    fn select(&mut self, table: &str, where_clause: &str, columns: &[String]) -> &str {
        let by_columns = self
            .select
            .entry(table.to_string())
            .or_default()
            .entry(where_clause.to_string())
            .or_default();
        if !by_columns.contains_key(columns) {
            let mut selected: Vec<String> = columns.iter().map(|c| quote(c)).collect();
            selected.push(quote(COLUMN_HLCS_COLUMN));
            let sql = format!(
                "SELECT {} FROM {} WHERE {where_clause}",
                selected.join(", "),
                quote(table)
            );
            by_columns.insert(columns.to_vec(), sql);
        }
        &by_columns[columns]
    }

    fn update(&mut self, table: &str, where_clause: &str) -> &str {
        let by_where = self.update.entry(table.to_string()).or_default();
        if !by_where.contains_key(where_clause) {
            let sql = format!(
                "UPDATE {} SET \"{COLUMN_SIGS_COLUMN}\" = \
                 json_patch(COALESCE(\"{COLUMN_SIGS_COLUMN}\", '{{}}'), ?) WHERE {where_clause}",
                quote(table),
            );
            by_where.insert(where_clause.to_string(), sql);
        }
        &by_where[where_clause]
    }
}

/// Appends `text` to `out` as a JSON string.
fn push_json_string(out: &mut String, text: &str) {
    if text
        .chars()
        .all(|c| c != '"' && c != '\\' && !c.is_control())
    {
        out.push('"');
        out.push_str(text);
        out.push('"');
    } else {
        out.push_str(&JsonValue::String(text.to_string()).to_string());
    }
}

/// Reads the pending columns of one row as it holds them now and appends
/// their preimages. `None` for a row the transaction deleted.
fn read_row(
    conn: &Connection,
    sql: &mut SqlTexts,
    pending: PendingRow,
    preimages: &mut Vec<Vec<u8>>,
) -> Result<Option<RowToSign>> {
    let PendingRow {
        table,
        row_key,
        pk,
        columns,
        ..
    } = pending;
    let (where_clause, pk_params) = row_filter(&table, &row_key, pk.as_deref())?;
    let select = sql.select(&table, &where_clause, &columns);
    let mut stmt = conn.prepare_cached(select).map_err(DatabaseError::from)?;
    let mut found = stmt
        .query(rusqlite::params_from_iter(pk_params.iter()))
        .map_err(DatabaseError::from)?;
    let Some(row) = found.next().map_err(DatabaseError::from)? else {
        return Ok(None);
    };
    let raw: Option<String> = row.get(columns.len()).map_err(DatabaseError::from)?;
    let hlcs = column_hlcs(&table, raw)?;
    for (i, column) in columns.iter().enumerate() {
        let value = convert_value_ref_to_json(row.get_ref(i).map_err(DatabaseError::from)?)?;
        // A statement can fail after its trigger recorded a pending HLC.
        // SQLite rolls the row back but not this in-memory record, so always
        // sign against the HLC that actually persisted with the row.
        let stamped = hlcs.get(column).and_then(JsonValue::as_str);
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
fn write_signatures(
    conn: &Connection,
    sql: &mut SqlTexts,
    row: &RowToSign,
    patch: String,
) -> Result<()> {
    let update = sql.update(&row.table, &row.where_clause);
    let mut params: Vec<SqlValue> = Vec::with_capacity(1 + row.pk_params.len());
    params.push(SqlValue::Text(patch));
    params.extend(row.pk_params.iter().cloned());
    conn.prepare_cached(update)
        .and_then(|mut stmt| stmt.execute(rusqlite::params_from_iter(params.iter())))
        .map_err(DatabaseError::from)?;
    Ok(())
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
