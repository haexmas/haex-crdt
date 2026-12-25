//! Signs a store written before signatures were required, once, on the
//! first open with this version (spec 003, User Story 3, research R8).
//!
//! Per synced table, in its own `IMMEDIATE` transaction, every column a
//! scan would ship is signed by this store under the HLC it ships with, and
//! queued for resend: peers that refused its unsigned values receive them
//! again, now signed. Values that came from other stores are signed too;
//! where they came from can no longer be checked, and from here on every
//! value is signed when it is written. A table is signed in batches of
//! [`BATCH_ROWS`] rows in the order of its primary key, each batch in its
//! own transaction that records the key of its last row, so an interrupted
//! pass resumes after the last batch it committed and holds no more than
//! one batch in memory. Then the changes of every held group are signed,
//! and the pass is recorded as complete.
//!
//! Each row's resend gets a delivery HLC of its own: one delivery per table
//! would be one group of the whole table, too big to page or to hold.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

mod resign;
mod rows;
mod unsigned;
mod zero;

pub(super) use resign::resign_rejected;
pub(super) use unsigned::{check_signable, record_unsigned, sign_left_unsigned};
pub(super) use zero::renew_negative_zero;

use rows::{key_order, parse_cursor, read_rows, RowToSign};
use serde_json::Value as JsonValue;

use crate::crdt::apply::{column_sig_preimage, column_sig_preimage_from_parts};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::store;
use crate::crdt::resend;
use crate::crdt::scanner::row_key::row_key_filter;
use crate::crdt::scanner::{partition_columns, ColumnChange};
use crate::crdt::sign::json::{sign_columns_json, ColumnToSign};
use crate::crdt::trigger::{
    drop_misplaced_triggers, get_table_schema, has_misplaced_triggers, has_no_crdt_triggers,
    is_safe_identifier, setup_triggers_for_table,
};
use crate::db::core::value::encode_hex;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::{SignatureProvider, Verdict};
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Config key set to `complete` once the pass has finished.
pub(crate) const CONFIG_KEY_SIGNATURES_UPGRADE: &str = "signatures_upgrade";
/// Prefix of the per-table config keys of an unfinished pass. The value is
/// `done`, or the key of the last row signed as a JSON array.
const TABLE_DONE_PREFIX: &str = "signatures_upgrade_table:";
/// The value of a table's config key once all its rows are signed.
const TABLE_DONE: &str = "done";
/// Rows the pass reads, signs and, in the upgrade, commits at a time.
const BATCH_ROWS: usize = 500;

#[cfg(test)]
thread_local! {
    /// Tests: fail the pass before it signs table number N (from 0) of
    /// this run.
    pub(super) static FAIL_BEFORE_TABLE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Tests: fail the pass before it signs batch number N (from 0) of
    /// this run.
    pub(super) static FAIL_BEFORE_BATCH: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Tests: rows per batch in place of [`BATCH_ROWS`].
    pub(super) static TEST_BATCH_ROWS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

fn batch_rows() -> usize {
    #[cfg(test)]
    if let Some(rows) = TEST_BATCH_ROWS.with(|n| n.get()) {
        return rows;
    }
    BATCH_ROWS
}

/// Runs the pass unless it completed before. Returns the number of values
/// it signed and queued. An error leaves the batches committed so far
/// recorded.
pub(super) fn sign_existing_values(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    if config_value(conn, CONFIG_KEY_SIGNATURES_UPGRADE)?.as_deref() == Some("complete") {
        return Ok(0);
    }
    let mut signed = 0;
    #[cfg(test)]
    let mut started = 0;
    #[cfg(test)]
    let mut batches = 0;
    for table in discover_crdt_tables(conn)? {
        let key = format!("{TABLE_DONE_PREFIX}{table}");
        let mut after = match config_value(conn, &key)? {
            Some(value) if value == TABLE_DONE => continue,
            Some(value) => Some(parse_cursor(&table, &value)?),
            None => None,
        };
        #[cfg(test)]
        {
            if FAIL_BEFORE_TABLE.with(|n| n.get()) == Some(started) {
                return Err(DatabaseError::ValidationError {
                    reason: format!("test: signature upgrade stopped before '{table}'"),
                }
                .into());
            }
            started += 1;
        }
        loop {
            #[cfg(test)]
            {
                if FAIL_BEFORE_BATCH.with(|n| n.get()) == Some(batches) {
                    return Err(DatabaseError::ValidationError {
                        reason: format!("test: signature upgrade stopped in '{table}'"),
                    }
                    .into());
                }
                batches += 1;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(DatabaseError::from)?;
            let batch = sign_batch(&tx, &table, hlc, provider, Values::All, after.as_deref())?;
            signed += batch.signed;
            after = batch.last;
            match &after {
                Some(last) => set_config(&tx, &key, &JsonValue::from(last.clone()).to_string())?,
                None => set_config(&tx, &key, TABLE_DONE)?,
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
    sign_held_groups(&tx, provider)?;
    set_config(&tx, CONFIG_KEY_SIGNATURES_UPGRADE, "complete")?;
    tx.execute(
        &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key GLOB ?1"),
        [format!("{TABLE_DONE_PREFIX}*")],
    )
    .map_err(DatabaseError::from)?;
    tx.commit().map_err(DatabaseError::from)?;
    Ok(signed)
}

/// Signs and queues every shipped column of `table` inside `tx`; returns
/// how many. Reads one batch at a time, so memory stays bounded; the caller
/// commits all of it at once.
fn sign_table(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
    values: Values<'_>,
) -> Result<usize> {
    let mut signed = 0;
    let mut after = None;
    loop {
        let batch = sign_batch(tx, table, hlc, provider, values, after.as_deref())?;
        signed += batch.signed;
        after = batch.last;
        if after.is_none() {
            return Ok(signed);
        }
    }
}

/// Which values of a table a pass signs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Values<'a> {
    /// Every value a scan ships.
    All,
    /// The values whose stored signature does not verify: a rebuilt table
    /// may hold signatures that are still right, for the same table and key.
    /// A value without an HLC of its own, such as a former key column, is
    /// given its row's HLC first (see [`rows::read_rows`]).
    Unverified,
    /// The values that carry this mark: what a migration of an open stamped
    /// (see [`unsigned`]). The migration queued what peers have to receive
    /// again, so these are not queued.
    Marked(&'a str),
    /// The values whose stored signature the provider answers `Invalid`: what a
    /// consumer's changed provider no longer accepts (spec 010). An unknown
    /// signer and a value without a signature are left as they are.
    Rejected,
    /// The values whose stored signature is valid for a spelling with a
    /// negative zero, and for that one only (see [`zero`]).
    NegativeZero,
}

/// What one batch of [`sign_batch`] did.
struct Batch {
    /// The values signed and queued.
    signed: usize,
    /// The key of its last row when the batch was full and more rows may
    /// follow; `None` once the table is through.
    last: Option<Vec<JsonValue>>,
}

/// Signs and queues the shipped columns of the next [`batch_rows`] rows of
/// `table` after the key `after`, in the order of its primary key.
fn sign_batch(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
    values: Values<'_>,
    after: Option<&[JsonValue]>,
) -> Result<Batch> {
    let nothing = Batch {
        signed: 0,
        last: None,
    };
    if !is_safe_identifier(table) {
        return Ok(nothing);
    }
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let has = |name: &str| schema.iter().any(|c| c.name == name);
    if !has(HLC_TIMESTAMP_COLUMN) || !has(COLUMN_HLCS_COLUMN) || !has(COLUMN_SIGS_COLUMN) {
        return Ok(nothing);
    }
    let (schema_key_columns, data_columns) = partition_columns(&schema);
    let key_columns = key_order(tx, table)?;
    if key_columns.is_empty() {
        return Ok(nothing);
    }

    let limit = batch_rows();
    let (rows, last) = read_rows(
        tx,
        table,
        &key_columns,
        &schema_key_columns,
        &data_columns,
        after,
        limit,
        matches!(values, Values::Unverified | Values::Rejected),
    )?;
    let full = rows.len() == limit;
    let rows = match values {
        Values::All => rows,
        Values::Unverified => unverified(table, provider, rows),
        Values::Marked(mark) => unsigned::marked(rows, mark),
        Values::Rejected => resign::rejected(table, provider, rows),
        Values::NegativeZero => zero::signed_with_sign(table, provider, rows)?,
    };
    let queue = !matches!(values, Values::Marked(_));
    let signed = sign_rows(tx, table, hlc, provider, rows, queue)?;
    Ok(Batch {
        signed,
        last: if full { last } else { None },
    })
}

/// `rows` with only the columns whose stored signature does not verify.
fn unverified(
    table: &str,
    provider: &dyn SignatureProvider,
    rows: Vec<RowToSign>,
) -> Vec<RowToSign> {
    rows.into_iter()
        .map(|mut row| {
            let (row_key, sigs) = (&row.row_key, &row.sigs);
            row.columns.retain(|(column, hlc, value)| {
                let Some(sig) = sigs.get(column) else {
                    return true;
                };
                let preimage = column_sig_preimage_from_parts(table, row_key, column, hlc, value);
                provider.verify_column(&preimage, sig) != Verdict::Valid
            });
            row
        })
        .collect()
}

/// Signs `rows`, writes the signatures and, if `queue`, queues each row's
/// columns for resend under a delivery HLC of its own; returns the values
/// signed.
fn sign_rows(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
    rows: Vec<RowToSign>,
    queue: bool,
) -> Result<usize> {
    let update = format!(
        "UPDATE \"{table}\" SET {COLUMN_SIGS_COLUMN} = \
         CASE WHEN json_valid(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}')) \
         THEN json_patch(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), ?1) ELSE ?1 END, \
         {COLUMN_HLCS_COLUMN} = CASE WHEN ?2 = '{{}}' THEN {COLUMN_HLCS_COLUMN} \
         ELSE json_patch(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'), ?2) END WHERE "
    );
    let mut signed = 0;
    let mut last_delivery = None;
    for row in rows {
        if row.columns.is_empty() {
            continue;
        }
        let to_sign: Vec<ColumnToSign<'_>> = row
            .columns
            .iter()
            .map(|(column, hlc, value)| ColumnToSign { column, hlc, value })
            .collect();
        let signatures = sign_columns_json(provider, table, &row.row_key, &to_sign)?;
        let (where_clause, pk_params) = row_key_filter(table, &row.row_key)?;
        let mut params = vec![
            rusqlite::types::Value::Text(JsonValue::Object(signatures).to_string()),
            rusqlite::types::Value::Text(JsonValue::Object(row.stamped).to_string()),
        ];
        params.extend(pk_params);
        tx.execute(
            &format!("{update}{where_clause}"),
            rusqlite::params_from_iter(params.iter()),
        )
        .map_err(DatabaseError::from)?;

        signed += row.columns.len();
        if !queue {
            continue;
        }
        let delivery = hlc.new_timestamp().map_err(DatabaseError::from)?;
        let delivered_at = delivery.to_string();
        for (column, _, _) in &row.columns {
            resend::queue_local_write(tx, table, &row.row_key, column, &delivered_at)?;
        }
        last_delivery = Some(delivery);
    }
    if let Some(delivery) = last_delivery {
        HlcService::persist_timestamp(tx, &delivery).map_err(DatabaseError::from)?;
    }
    Ok(signed)
}

/// Signs and queues every shipped column of `table` after a rename: a
/// signature covers the table's name, so the ones made under the old name
/// no longer verify. Triggers the rename carried along are replaced by
/// triggers for the new name first, so later writes sign under it too.
pub(crate) fn resign_table_identity(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    if drop_misplaced_triggers(tx, table).map_err(DatabaseError::from)? {
        setup_triggers_for_table(tx, table, true).map_err(DatabaseError::from)?;
    }
    sign_table(tx, table, hlc, provider, Values::All)
}

/// [`resign_table_identity`] for every synced table that carries triggers
/// made for another table: a migration renamed it. The triggers stay in
/// place until its values are signed, so an open that fails before signs
/// them on the next open.
///
/// The same for every synced table that carries no CRDT trigger at all: a
/// migration created it, or rebuilt it (spec 005), and may have filled it
/// with rows that keep the HLCs they had in another table. Their stored
/// signatures, if any were copied, cover the old table or the old key, so
/// every value whose stored signature does not verify is signed again
/// under its HLC and queued for resend. Rows without an HLC are left to the
/// stamp pass. Returns the number of values signed.
pub(super) fn sign_renamed_tables(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    let mut renamed = Vec::new();
    for table in discover_crdt_tables(conn)? {
        if has_misplaced_triggers(conn, &table).map_err(DatabaseError::from)? {
            renamed.push((table, Values::All));
        } else if has_no_crdt_triggers(conn, &table).map_err(DatabaseError::from)? {
            renamed.push((table, Values::Unverified));
        }
    }
    if renamed.is_empty() {
        return Ok(0);
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DatabaseError::from)?;
    let mut signed = 0;
    for (table, values) in renamed {
        drop_misplaced_triggers(&tx, &table).map_err(DatabaseError::from)?;
        setup_triggers_for_table(&tx, &table, true).map_err(DatabaseError::from)?;
        signed += sign_table(&tx, &table, hlc, provider, values)?;
    }
    tx.commit().map_err(DatabaseError::from)?;
    Ok(signed)
}

/// Signs the changes of every held group, so they verify when retried.
fn sign_held_groups(tx: &Transaction<'_>, provider: &dyn SignatureProvider) -> Result<()> {
    for group in store::all(tx)? {
        let changes = sign_changes(group.changes, group.id, provider)?;
        store::rewrite_changes(tx, group.id, &changes)?;
    }
    Ok(())
}

/// `changes` of held group `id` with a signature of this store each.
fn sign_changes(
    changes: Vec<ColumnChange>,
    id: i64,
    provider: &dyn SignatureProvider,
) -> Result<Vec<ColumnChange>> {
    let preimages: Vec<Vec<u8>> = changes.iter().map(column_sig_preimage).collect();
    let signatures = provider.sign_columns(&preimages)?;
    if signatures.len() != changes.len() || signatures.iter().any(Vec::is_empty) {
        return Err(DatabaseError::ValidationError {
            reason: format!("signature provider did not sign every change of held group {id}"),
        }
        .into());
    }
    Ok(changes
        .into_iter()
        .zip(signatures)
        .map(|(mut change, signature)| {
            change.sig = Some(JsonValue::String(encode_hex(&signature)));
            change
        })
        .collect())
}

fn config_value(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            &format!("SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
            [key],
            |r| r.get(0),
        )
        .optional()
        .map_err(DatabaseError::from)?)
}

pub(super) fn set_config(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) VALUES (?1, 'system', ?2) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value"
        ),
        [key, value],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}
