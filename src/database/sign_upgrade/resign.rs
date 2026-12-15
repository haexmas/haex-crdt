//! Signs again the values a store's provider rejects, once per key (spec 010). Part of
//! [`super`]: it reuses the batches, the cursor records and the resend queue of the upgrade pass.

use rusqlite::{Connection, TransactionBehavior};
use serde_json::Value as JsonValue;

use super::rows::RowToSign;
use super::{
    column_sig_preimage_from_parts, config_value, discover_crdt_tables, parse_cursor, set_config,
    sign_batch, DatabaseError, HlcService, Result, SignatureProvider, Values, TABLE_CRDT_CONFIGS,
    TABLE_DONE,
};
use crate::signature::Verdict;

/// Prefix of the record that a pass finished; the pass key follows.
const DONE_PREFIX: &str = "signatures_resigned:";
/// Prefix of the per-table cursors of an unfinished pass: `<prefix><key>:<table>`.
const TABLE_PREFIX: &str = "signatures_resigned_table:";
/// The longest pass key.
const MAX_KEY_BYTES: usize = 64;

/// Whether `key` is a name for a pass: 1 to 64 printable ASCII characters without a space.
fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES && key.bytes().all(|b| b.is_ascii_graphic())
}

/// `rows` with only the columns whose stored signature the provider answers `Invalid`.
pub(super) fn rejected(
    table: &str,
    provider: &dyn SignatureProvider,
    rows: Vec<RowToSign>,
) -> Vec<RowToSign> {
    rows.into_iter()
        .map(|mut row| {
            let (row_key, sigs) = (&row.row_key, &row.sigs);
            row.columns.retain(|(column, hlc, value)| {
                let Some(sig) = sigs.get(column) else {
                    return false;
                };
                let preimage = column_sig_preimage_from_parts(table, row_key, column, hlc, value);
                provider.verify_column(&preimage, sig) == Verdict::Invalid
            });
            row.stamped.retain(|column, _| {
                row.columns
                    .iter()
                    .any(|(selected, _, _)| selected == column)
            });
            row
        })
        .collect()
}

/// Runs the pass `key` unless it finished before: signs again, with `provider`, every value whose
/// stored signature it answers `Invalid`, and queues it for resend. Returns how many it signed. An
/// error leaves the batches committed so far recorded, and the next call goes on after them.
pub(in crate::database) fn resign_rejected(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
    key: &str,
) -> Result<usize> {
    if !is_valid_key(key) {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "the key of a re-signing pass is 1 to {MAX_KEY_BYTES} printable ASCII characters"
            ),
        }
        .into());
    }
    let done_key = format!("{DONE_PREFIX}{key}");
    if config_value(conn, &done_key)?.as_deref() == Some("complete") {
        return Ok(0);
    }
    let cursor_prefix = format!("{TABLE_PREFIX}{key}:");
    let mut cursor_keys = Vec::new();
    let mut signed = 0;
    #[cfg(test)]
    let mut batches = 0;
    for table in discover_crdt_tables(conn)? {
        let cursor_key = format!("{cursor_prefix}{table}");
        cursor_keys.push(cursor_key.clone());
        let mut after = match config_value(conn, &cursor_key)? {
            Some(value) if value == TABLE_DONE => continue,
            Some(value) => Some(parse_cursor(&table, &value)?),
            None => None,
        };
        loop {
            #[cfg(test)]
            {
                if super::FAIL_BEFORE_BATCH.with(|n| n.get()) == Some(batches) {
                    return Err(DatabaseError::ValidationError {
                        reason: format!("test: re-signing stopped in '{table}'"),
                    }
                    .into());
                }
                batches += 1;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(DatabaseError::from)?;
            let batch = sign_batch(
                &tx,
                &table,
                hlc,
                provider,
                Values::Rejected,
                after.as_deref(),
            )?;
            signed += batch.signed;
            after = batch.last;
            match &after {
                Some(last) => {
                    set_config(&tx, &cursor_key, &JsonValue::from(last.clone()).to_string())?
                }
                None => set_config(&tx, &cursor_key, TABLE_DONE)?,
            }
            tx.commit().map_err(DatabaseError::from)?;
            if after.is_none() {
                break;
            }
        }
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DatabaseError::from)?;
    set_config(&tx, &done_key, "complete")?;
    for cursor_key in cursor_keys {
        tx.execute(
            &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
            [&cursor_key],
        )
        .map_err(DatabaseError::from)?;
    }
    tx.commit().map_err(DatabaseError::from)?;
    Ok(signed)
}
