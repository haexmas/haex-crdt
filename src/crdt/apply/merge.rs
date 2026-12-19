//! Two rows found to be one (spec 011, US2).
//!
//! Rows that collide on a merge index (a `UNIQUE` index whose name ends in
//! `_merge`) are one row found twice. The survivor is the row whose
//! canonical row key is the smaller byte string: every store computes it
//! alike, whatever the claims' HLCs, and a survivor's key is always smaller,
//! so merges chain without cycles (research R3).
//!
//! The store that meets the collision writes a merge record into
//! [`MERGED_ROWS_TABLE`], stamped and signed as its own write like the
//! clear of [`super::unique`]. Every store that holds a record runs the same
//! fan-out once the record lands ([`fan_out`], [`references`]): the merged row's newer cells
//! move into the survivor, every foreign key naming the merged row is
//! rewritten to the survivor, and the merged row goes without a tombstone.
//! A moved or rewritten cell keeps its HLC, so last-writer-wins orders it as
//! before, and is signed by this store and queued to ship again, since its
//! row or value changed (FR-007, research R4). A late change naming a
//! merged row is redirected to the survivor before it is written
//! ([`Merges`]). A merge never records a conflict (FR-008).
//!
//! A received record whose survivor is not on this store yet, and every
//! record on a store whose policy has no local signer, cannot apply: it goes
//! to the policy as a `UNIQUE` constraint, which holds it under
//! [`super::SignatureApplyPolicy`] until a retry finds the survivor.

mod fan_out;
mod redirect;
mod references;

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::apply::report::{ApplyOutcome, SkipReason, SkippedChange};
use crate::crdt::apply::row::fetch_existing_hlcs;
use crate::crdt::columns::{HLC_TIMESTAMP_COLUMN, MERGED_ROWS_TABLE};
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::scanner::row_key::row_key_json;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

pub(super) use redirect::Merges;

/// Merges the row `plan` writes with `holder`, the stored row it collides
/// with on a merge index: writes the merge record, then makes `plan` write
/// into the survivor. Returns `false` when nothing of `plan` is left to
/// write, every incoming cell being older than the survivor's.
pub(super) fn merge_collision(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    signer: &dyn SignatureProvider,
    merges: &mut Merges,
    plan: &mut PlannedWrite<'_>,
    holder: &str,
    outcome: &mut ApplyOutcome,
) -> Result<bool> {
    let incoming = planned_row_key(plan)?;
    let incoming_survives = incoming.as_bytes() < holder.as_bytes();
    let (merged, survivor) = if incoming_survives {
        (holder.to_string(), incoming)
    } else {
        (incoming, holder.to_string())
    };
    write_record(
        tx,
        hlc_service,
        signer,
        merges,
        plan.table_name,
        &merged,
        &survivor,
        &plan.row_hlc,
    )?;
    outcome.report.merged += 1;
    if incoming_survives {
        // Frees the merge index's values for the incoming row.
        merges.absorb(tx, plan.table_name, &merged, &survivor)?;
    } else {
        let survivor_pks = parse_key(&survivor)?;
        let (where_clause, pk_values) =
            build_pk_where_from_map(&survivor_pks).ok_or_else(|| unusable(&survivor))?;
        plan.row_pks = survivor_pks;
        plan.where_clause = where_clause;
        plan.pk_values = pk_values;
        plan.redirected = true;
    }
    replan(tx, plan, outcome)
}

/// Writes the record that row `merged` of `table` merged into `survivor`,
/// stamped after `newest_seen` and signed with `signer`.
#[allow(clippy::too_many_arguments)]
fn write_record(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    signer: &dyn SignatureProvider,
    merges: &mut Merges,
    table: &str,
    merged: &str,
    survivor: &str,
    newest_seen: &str,
) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT OR IGNORE INTO {MERGED_ROWS_TABLE} (table_name, merged_pks, survivor_pks) \
             VALUES (?1, ?2, ?3)"
        ),
        (table, merged, survivor),
    )?;
    let key: Map<String, JsonValue> = [
        ("table_name".to_string(), JsonValue::from(table)),
        ("merged_pks".to_string(), JsonValue::from(merged)),
    ]
    .into_iter()
    .collect();
    let (where_clause, pk_values) =
        build_pk_where_from_map(&key).ok_or_else(|| unusable(merged))?;
    let row_hlc: String = tx.query_row(
        &format!(
            "SELECT COALESCE({HLC_TIMESTAMP_COLUMN}, '') FROM {MERGED_ROWS_TABLE} \
             WHERE table_name = ?1 AND merged_pks = ?2"
        ),
        (table, merged),
        |row| row.get(0),
    )?;
    let row_key = row_key_json([
        ("table_name", &key["table_name"]),
        ("merged_pks", &key["merged_pks"]),
    ])?;
    let stamp = LocalStamp::after(tx, hlc_service, newest_seen)?;
    let row = LocalRow {
        table_name: MERGED_ROWS_TABLE,
        row_key: &row_key,
        where_clause: &where_clause,
        pk_values: &pk_values,
        row_hlc: &row_hlc,
        has_sigs_column: true,
    };
    let cells = [(
        "survivor_pks".to_string(),
        SqlValue::Text(survivor.to_string()),
    )];
    write_local_cells(tx, signer, &row, &cells, &stamp)?;
    merges.recorded(table, merged, survivor, stamp.delivery)
}

/// Selects `plan`'s columns again against the row it now writes: a column
/// no newer than the stored one is stale. Returns `false` if none is left.
pub(super) fn replan(
    tx: &Transaction<'_>,
    plan: &mut PlannedWrite<'_>,
    outcome: &mut ApplyOutcome,
) -> Result<bool> {
    let existing = fetch_existing_hlcs(tx, plan.table_name, &plan.where_clause, &plan.pk_values)?;
    plan.exists = existing.is_some();
    let (row_hlc, mut column_hlcs) = existing.unwrap_or_default();
    plan.staged.retain(|staged| {
        let stored = column_hlcs
            .get(&staged.change.column_name)
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let newer = hlc_is_newer(&staged.change.hlc_timestamp, stored);
        if !newer {
            outcome.report.skipped_stale += 1;
            outcome.skipped.push(SkippedChange {
                input_index: staged.input_index,
                reason: SkipReason::Stale,
            });
        }
        newer
    });
    if plan.staged.is_empty() {
        return Ok(false);
    }
    plan.row_hlc = row_hlc;
    for staged in &plan.staged {
        if hlc_is_newer(&staged.change.hlc_timestamp, &plan.row_hlc) {
            plan.row_hlc = staged.change.hlc_timestamp.clone();
        }
        column_hlcs.insert(
            staged.change.column_name.clone(),
            JsonValue::String(staged.change.hlc_timestamp.clone()),
        );
    }
    plan.column_hlcs_json = serde_json::to_string(&column_hlcs).map_err(|source| {
        DatabaseError::SerializationError {
            context: "column HLCs".to_string(),
            source,
        }
    })?;
    Ok(true)
}

/// The canonical key of the row `plan` writes, from its key values in
/// schema order.
fn planned_row_key(plan: &PlannedWrite<'_>) -> Result<String> {
    Ok(row_key_json(
        plan.schema
            .iter()
            .filter(|c| c.is_pk)
            .filter_map(|c| Some((c.name.as_str(), plan.row_pks.get(&c.name)?))),
    )?)
}

fn parse_key(key: &str) -> Result<Map<String, JsonValue>> {
    serde_json::from_str(key).map_err(|_| unusable(key).into())
}

fn unusable(key: &str) -> DatabaseError {
    DatabaseError::ValidationError {
        reason: format!("unusable row key {key} in a merge"),
    }
}
