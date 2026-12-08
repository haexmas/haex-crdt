//! Signs a store written before signatures were required, once, on the
//! first open with this version (spec 003, User Story 3, research R8).
//!
//! Per synced table, in its own `IMMEDIATE` transaction, every column a
//! scan would ship is signed by this store under the HLC it ships with, and
//! queued for resend: peers that refused its unsigned values receive them
//! again, now signed. Values that came from other stores are signed too;
//! where they came from can no longer be checked, and from here on every
//! value is signed when it is written. Each table is recorded when done, so
//! an interrupted pass resumes with the rest. Then the changes of every
//! held group are signed, and the pass is recorded as complete.
//!
//! Each row's resend gets a delivery HLC of its own: one delivery per table
//! would be one group of the whole table, too big to page or to hold.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::column_sig_preimage;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::store;
use crate::crdt::resend;
use crate::crdt::scanner::row_key::{row_key_filter, row_key_json};
use crate::crdt::scanner::{partition_columns, shipped_hlc};
use crate::crdt::sign::json::{sign_columns_json, ColumnToSign};
use crate::crdt::trigger::{
    drop_misplaced_triggers, get_table_schema, is_safe_identifier, setup_triggers_for_table,
};
use crate::db::core::convert_value_ref_to_json;
use crate::db::core::value::encode_hex;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::SignatureProvider;
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Config key set to `complete` once the pass has finished.
pub(crate) const CONFIG_KEY_SIGNATURES_UPGRADE: &str = "signatures_upgrade";
/// Prefix of the per-table config keys of an unfinished pass.
const TABLE_DONE_PREFIX: &str = "signatures_upgrade_table:";

#[cfg(test)]
thread_local! {
    /// Tests: fail the pass before it signs table number N (from 0) of
    /// this run.
    pub(super) static FAIL_BEFORE_TABLE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Runs the pass unless it completed before. Returns the number of values
/// it signed and queued. An error leaves the tables done so far recorded.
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
    for table in discover_crdt_tables(conn)? {
        let key = format!("{TABLE_DONE_PREFIX}{table}");
        if config_value(conn, &key)?.is_some() {
            continue;
        }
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
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DatabaseError::from)?;
        signed += sign_table(&tx, &table, hlc, provider)?;
        set_config(&tx, &key, "done")?;
        tx.commit().map_err(DatabaseError::from)?;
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

/// One row as the pass reads it: its key and the columns a scan ships,
/// each with its HLC and value.
struct RowToSign {
    row_key: String,
    columns: Vec<(String, String, JsonValue)>,
}

/// Signs and queues every shipped column of `table`; returns how many.
fn sign_table(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    if !is_safe_identifier(table) {
        return Ok(0);
    }
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let has = |name: &str| schema.iter().any(|c| c.name == name);
    if !has(HLC_TIMESTAMP_COLUMN) || !has(COLUMN_HLCS_COLUMN) || !has(COLUMN_SIGS_COLUMN) {
        return Ok(0);
    }
    let (pk_columns, data_columns) = partition_columns(&schema);
    if pk_columns.is_empty() {
        return Ok(0);
    }

    let rows = read_rows(tx, table, &pk_columns, &data_columns)?;
    let update = format!(
        "UPDATE \"{table}\" SET {COLUMN_SIGS_COLUMN} = \
         CASE WHEN json_valid(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}')) \
         THEN json_patch(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), ?1) ELSE ?1 END WHERE "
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
        let mut params = vec![rusqlite::types::Value::Text(
            JsonValue::Object(signatures).to_string(),
        )];
        params.extend(pk_params);
        tx.execute(
            &format!("{update}{where_clause}"),
            rusqlite::params_from_iter(params.iter()),
        )
        .map_err(DatabaseError::from)?;

        let delivery = hlc.new_timestamp().map_err(DatabaseError::from)?;
        let delivered_at = delivery.to_string();
        for (column, _, _) in &row.columns {
            resend::queue(tx, table, &row.row_key, column, &delivered_at)?;
        }
        signed += row.columns.len();
        last_delivery = Some(delivery);
    }
    if let Some(delivery) = last_delivery {
        HlcService::persist_timestamp(tx, &delivery).map_err(DatabaseError::from)?;
    }
    Ok(signed)
}

/// Signs and queues every shipped column of `table` after a rename: a
/// signature covers the table's name, so the ones made under the old name
/// no longer verify.
pub(crate) fn resign_table_identity(
    tx: &Transaction<'_>,
    table: &str,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    sign_table(tx, table, hlc, provider)
}

/// The synced tables a rename left with CRDT triggers made for another
/// table, given triggers of their own and [`resign_table_identity`]. Every
/// such trigger is dropped before any table gets its own: setting up a
/// table's triggers replaces those of its name wherever they are, which,
/// after two tables swapped names, are the mark of the other one.
pub(crate) fn resign_renamed_tables(
    tx: &Transaction<'_>,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<Vec<String>> {
    let mut renamed = Vec::new();
    for table in discover_crdt_tables(tx)? {
        if drop_misplaced_triggers(tx, &table).map_err(DatabaseError::from)? {
            renamed.push(table);
        }
    }
    for table in &renamed {
        setup_triggers_for_table(tx, table, true).map_err(DatabaseError::from)?;
        resign_table_identity(tx, table, hlc, provider)?;
    }
    Ok(renamed)
}

/// [`resign_renamed_tables`] on open, in a transaction of its own. The
/// carried triggers stay until the values are signed, so an open that
/// fails before leaves the work to the next. Returns the number of tables.
pub(super) fn sign_renamed_tables(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DatabaseError::from)?;
    let renamed = resign_renamed_tables(&tx, hlc, provider)?;
    tx.commit().map_err(DatabaseError::from)?;
    Ok(renamed.len())
}

/// Every row of `table` with the columns a scan ships, by the scanner's
/// rule ([`shipped_hlc`]).
fn read_rows(
    tx: &Transaction<'_>,
    table: &str,
    pk_columns: &[&crate::crdt::trigger::ColumnInfo],
    data_columns: &[&crate::crdt::trigger::ColumnInfo],
) -> Result<Vec<RowToSign>> {
    let selected: Vec<String> = pk_columns
        .iter()
        .chain(data_columns)
        .map(|c| format!("\"{}\"", c.name))
        .chain([
            format!("\"{HLC_TIMESTAMP_COLUMN}\""),
            format!("\"{COLUMN_HLCS_COLUMN}\""),
        ])
        .collect();
    let mut stmt = tx
        .prepare(&format!("SELECT {} FROM \"{table}\"", selected.join(", ")))
        .map_err(DatabaseError::from)?;
    let mut found = stmt.query([]).map_err(DatabaseError::from)?;
    let mut rows = Vec::new();
    let data_start = pk_columns.len();
    let hlc_index = data_start + data_columns.len();
    while let Some(row) = found.next().map_err(DatabaseError::from)? {
        let mut pk_values = Vec::with_capacity(pk_columns.len());
        for i in 0..data_start {
            pk_values.push(convert_value_ref_to_json(row.get_ref(i)?)?);
        }
        let row_key = row_key_json(
            pk_columns
                .iter()
                .map(|c| c.name.as_str())
                .zip(pk_values.iter()),
        )?;
        let row_hlc: Option<String> = row.get(hlc_index).map_err(DatabaseError::from)?;
        let raw_hlcs: Option<String> = row.get(hlc_index + 1).map_err(DatabaseError::from)?;
        let column_hlcs: Map<String, JsonValue> = match raw_hlcs {
            Some(raw) => {
                serde_json::from_str(&raw).map_err(|source| DatabaseError::SerializationError {
                    context: format!("{COLUMN_HLCS_COLUMN} of a row in '{table}'"),
                    source,
                })?
            }
            None => Map::new(),
        };
        let mut columns = Vec::new();
        for (offset, column) in data_columns.iter().enumerate() {
            let own = column_hlcs.get(&column.name).and_then(JsonValue::as_str);
            let Some(hlc) = shipped_hlc(own, row_hlc.as_deref(), column_hlcs.is_empty()) else {
                continue;
            };
            let value = convert_value_ref_to_json(row.get_ref(data_start + offset)?)?;
            columns.push((column.name.clone(), hlc.to_string(), value));
        }
        rows.push(RowToSign { row_key, columns });
    }
    Ok(rows)
}

/// Signs the changes of every held group, so they verify when retried.
fn sign_held_groups(tx: &Transaction<'_>, provider: &dyn SignatureProvider) -> Result<()> {
    for group in store::all(tx)? {
        let preimages: Vec<Vec<u8>> = group.changes.iter().map(column_sig_preimage).collect();
        let signatures = provider.sign_columns(&preimages)?;
        if signatures.len() != group.changes.len() || signatures.iter().any(Vec::is_empty) {
            return Err(DatabaseError::ValidationError {
                reason: format!(
                    "signature provider did not sign every change of held group {}",
                    group.id
                ),
            }
            .into());
        }
        let changes: Vec<_> = group
            .changes
            .into_iter()
            .zip(signatures)
            .map(|(mut change, signature)| {
                change.sig = Some(JsonValue::String(encode_hex(&signature)));
                change
            })
            .collect();
        store::rewrite_changes(tx, group.id, &changes)?;
    }
    Ok(())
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

fn set_config(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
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
