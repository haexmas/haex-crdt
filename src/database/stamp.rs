//! Stamps rows written before the HLC existed (open lifecycle step 6).
//!
//! The consumer's `DatabaseBootstrap` hook, and any migration that seeds
//! data, run before [`HlcService::initialize_in_place`]. Their rows land
//! with a NULL row-level HLC and a NULL column-HLC map, since the insert
//! trigger only fires `WHEN` the row HLC is set. The scanner skips a column
//! with no usable HLC, so a peer could never reconstruct those rows. A row
//! they delete from a synced table is logged in the delete log with a NULL
//! HLC (`current_hlc()` is NULL until the HLC exists), the same way.
//!
//! This pass gives each such row what the insert trigger would have given
//! it had the HLC existed: a fresh HLC as the row HLC, a column-HLC map
//! carrying that HLC for every tracked column, and a dirty mark on the
//! table. Delete-log entries share one HLC, and every other row shares a
//! later one. It only touches rows whose row HLC is NULL, so
//! a second open finds nothing and issues no HLC.

use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::Value as JsonValue;

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::HlcService;
use crate::crdt::scanner::partition_columns;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::sign::commit::sign_stored_columns;
use crate::crdt::sign::pending::PendingColumn;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::SignatureProvider;

use super::install::{build_column_hlcs_json, mark_dirty};

/// Stamp every row of every CRDT table whose row HLC is NULL, in one
/// IMMEDIATE transaction, and sign every column it stamps. Returns the
/// number of rows stamped. The HLC must already be initialized.
pub(super) fn stamp_unstamped_rows(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DatabaseError::from)?;

    // `(table, tracked columns)` for every table holding at least one
    // unstamped row. Collected first so a clean database issues no HLC.
    let mut pending: Vec<(String, Vec<String>)> = Vec::new();
    // The columns to sign once stamped.
    let mut to_sign: Vec<PendingColumn> = Vec::new();
    for table_name in discover_crdt_tables(&tx)? {
        // `discover_crdt_tables` identifies CRDT tables by their metadata
        // columns; tables that remain local never have those columns. The
        // delete log is one of them: a delete before the HLC existed logs
        // its entry with a NULL HLC.
        if !is_safe_identifier(&table_name) {
            continue;
        }
        let schema = get_table_schema(&tx, &table_name).map_err(DatabaseError::from)?;
        if !schema.iter().any(|c| c.name == COLUMN_HLCS_COLUMN) {
            continue;
        }
        let unstamped: bool = tx
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM \"{table_name}\" \
                     WHERE {HLC_TIMESTAMP_COLUMN} IS NULL)"
                ),
                [],
                |r| r.get(0),
            )
            .map_err(DatabaseError::from)?;
        if unstamped {
            let (pk_columns, data_columns) = partition_columns(&schema);
            let tracked: Vec<String> = data_columns.iter().map(|c| c.name.clone()).collect();
            let pks: Vec<&str> = pk_columns.iter().map(|c| c.name.as_str()).collect();
            for row_key in unstamped_row_keys(&tx, &table_name, &pks)? {
                to_sign.extend(tracked.iter().map(|column| PendingColumn {
                    table: table_name.clone(),
                    row_key: row_key.clone(),
                    column: column.clone(),
                }));
            }
            pending.push((table_name, tracked));
        }
    }

    if pending.is_empty() {
        return Ok(0);
    }

    // The delete log gets an earlier HLC than the rows. A migration that
    // deletes a row and inserts it again leaves a tombstone next to the live
    // row; on a tie the tombstone would shadow the insert on every peer. A
    // tombstone next to a live row always came first, so this keeps order.
    let (log, rows): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .partition(|(table_name, _)| table_name == DELETED_ROWS_TABLE);
    let mut stamped = 0;
    for tables in [log, rows] {
        if tables.is_empty() {
            continue;
        }
        let hlc_str = hlc
            .new_timestamp_and_persist(&tx)
            .map_err(DatabaseError::from)?
            .to_string();
        for (table_name, tracked) in tables {
            // Only metadata columns change, so the column-scoped update
            // trigger does not fire; the dirty mark is set here instead.
            stamped += tx
                .execute(
                    &format!(
                        "UPDATE \"{table_name}\" SET {HLC_TIMESTAMP_COLUMN} = ?1, \
                         {COLUMN_HLCS_COLUMN} = ?2 WHERE {HLC_TIMESTAMP_COLUMN} IS NULL"
                    ),
                    [&hlc_str, &build_column_hlcs_json(&tracked, &hlc_str)],
                )
                .map_err(DatabaseError::from)?;
            mark_dirty(&tx, &table_name)?;
        }
    }
    sign_stored_columns(&tx, provider, to_sign)?;
    tx.commit().map_err(DatabaseError::from)?;
    Ok(stamped)
}

/// The canonical row keys of the rows of `table` whose row HLC is NULL.
fn unstamped_row_keys(tx: &Transaction<'_>, table: &str, pks: &[&str]) -> Result<Vec<String>> {
    let select = format!(
        "SELECT {} FROM \"{table}\" WHERE {HLC_TIMESTAMP_COLUMN} IS NULL",
        pks.iter()
            .map(|pk| format!("\"{pk}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut stmt = tx.prepare(&select).map_err(DatabaseError::from)?;
    let mut rows = stmt.query([]).map_err(DatabaseError::from)?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next().map_err(DatabaseError::from)? {
        let mut values: Vec<JsonValue> = Vec::with_capacity(pks.len());
        for i in 0..pks.len() {
            values.push(convert_value_ref_to_json(
                row.get_ref(i).map_err(DatabaseError::from)?,
            )?);
        }
        keys.push(row_key_json(pks.iter().copied().zip(values.iter()))?);
    }
    Ok(keys)
}
