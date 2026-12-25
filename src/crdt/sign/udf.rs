//! `haex_sign_column(table, column, hlc, value, pk_name, pk_value, …)`, the
//! SQL function the CRDT triggers call for every column they stamp.
//!
//! In a deferred transaction it records the column as pending and returns
//! NULL; the crate signs it before `COMMIT`. In a migration of an open it
//! notes the table and returns [`SIGNATURE_TO_COME`]; the open signs it later.
//! Otherwise it signs at once and returns the signature as lowercase hex.
//! Either way the trigger replaces the column's old signature with the
//! result, so a NULL removes it.

use std::sync::Arc;

use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::Value as JsonValue;

use crate::crdt::apply::column_sig_preimage_from_parts;
use crate::crdt::columns::SIGN_FUNCTION_NAME;
use crate::crdt::migration_clock;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::sign::SIGNATURE_TO_COME;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::convert_value_ref_to_json;
use crate::db::core::value::encode_hex;
use crate::db::error::DatabaseError;
use crate::signature::SignatureProvider;

type CallError = Box<dyn std::error::Error + Send + Sync>;

/// Registers `haex_sign_column` on `conn`, and the functions a migration's
/// update triggers call for the clocks of the values it changes. Every connection whose
/// tables carry CRDT triggers needs them, beside `current_hlc()`.
/// `INNOCUOUS`, so a trigger may call them under `trusted_schema=OFF`.
pub fn register_sign_column_udf(
    conn: &Connection,
    provider: Arc<dyn SignatureProvider>,
    context: ConnectionContext,
) -> Result<(), DatabaseError> {
    migration_clock::register_udfs(conn)?;
    conn.create_scalar_function(
        SIGN_FUNCTION_NAME,
        -1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        move |ctx| {
            sign_column_call(ctx, provider.as_ref(), &context)
                .map_err(rusqlite::Error::UserFunctionError)
        },
    )
    .map_err(|source| DatabaseError::SqliteStep {
        step: format!("register {SIGN_FUNCTION_NAME} function"),
        source,
    })
}

fn sign_column_call(
    ctx: &Context<'_>,
    provider: &dyn SignatureProvider,
    context: &ConnectionContext,
) -> Result<Option<String>, CallError> {
    if crate::crdt::sign::signing_disabled() {
        return Ok(None);
    }
    if ctx.len() < 6 || !ctx.len().is_multiple_of(2) {
        return Err(format!(
            "{SIGN_FUNCTION_NAME} takes table, column, hlc, value and at least one \
             primary-key name and value, got {} arguments",
            ctx.len()
        )
        .into());
    }
    let text = |i: usize| -> Result<&str, CallError> {
        Ok(ctx.get_raw(i).as_str().map_err(|source| {
            format!("{SIGN_FUNCTION_NAME} argument {i} must be text: {source}")
        })?)
    };
    let mut pk: Vec<(&str, ValueRef<'_>)> = Vec::with_capacity((ctx.len() - 4) / 2);
    for i in (4..ctx.len()).step_by(2) {
        pk.push((text(i)?, ctx.get_raw(i + 1)));
    }
    let (table, column) = (text(0)?, text(1)?);
    if context.note_if_left_unsigned(table) {
        // A value no signature can cover fails its migration, not the open
        // that signs it later, which would fail every time.
        for (_, value) in &pk {
            convert_value_ref_to_json(*value)?;
        }
        convert_value_ref_to_json(ctx.get_raw(3))?;
        return Ok(Some(SIGNATURE_TO_COME.to_string()));
    }
    let hlc = ctx.get_raw(2).as_str().ok();
    if context.record_stamp_if_deferred(table, column, hlc, &pk)? {
        return Ok(None);
    }

    let pks: Vec<(&str, JsonValue)> = pk
        .iter()
        .map(|(name, value)| Ok((*name, convert_value_ref_to_json(*value)?)))
        .collect::<Result<_, DatabaseError>>()?;
    let row_key = row_key_json(pks.iter().map(|(name, value)| (*name, value)))?;
    let hlc: String = ctx.get(2)?;
    let value = convert_value_ref_to_json(ctx.get_raw(3))?;
    let preimage = column_sig_preimage_from_parts(table, &row_key, column, &hlc, &value);
    let signature = provider.sign_column(&preimage)?;
    if signature.is_empty() {
        return Err(empty_signature(table, column).into());
    }
    Ok(Some(encode_hex(&signature)))
}

/// The error for a provider that signed a column with no bytes (FR-003).
pub(crate) fn empty_signature(table: &str, column: &str) -> DatabaseError {
    DatabaseError::ValidationError {
        reason: format!("signature provider returned an empty signature for '{table}'.'{column}'"),
    }
}
