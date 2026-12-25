//! Two rows found to be one (spec 011, US2).
//!
//! A new row that collides on a stable `_merge` identity represents a
//! duplicate. The caller defers ambiguous transfers between established
//! rows. For a merge the survivor is the row whose
//! canonical row key is the smaller byte string: every store computes it
//! alike, whatever the claims' HLCs, and a survivor's key is always smaller,
//! so merges chain without cycles (research R3).
//!
//! A store that holds both rows merges them itself (research R4): the
//! merged row's newer cells move into the survivor with their own HLCs
//! ([`round`]'s `absorb`), every row referring to the merged row is pointed at the
//! survivor as this store's own write ([`references`]), and the merged row
//! is deleted through the delete log, its entry naming the survivor in
//! `merged_into`. All of an apply's merges share one local stamp, so they
//! travel as one group ([`Merges`]). A store that still holds the merged
//! row when that delete reaches it, and lets the delete win, merges the row
//! the same way before it deletes it. `merged_into` is no alias: it acts
//! only when the delete meets the row, and a later change follows the
//! ordinary delete and resurrection rules. A merge never records a conflict
//! (FR-008), and a store whose policy has no local signer merges nothing.
//!
//! A merge's own writes can cross other `UNIQUE` claims. Those are decided
//! by the claims' clocks as they were before the move; where no rule
//! applies, the policy decides about the group that set the merge off.

mod cells;
mod fan_out;
mod references;
mod round;

use rusqlite::Transaction;
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::apply::report::{ApplyOutcome, SkipReason, SkippedChange};
use crate::crdt::apply::row::{
    cell_hlcs, cell_wins, data_columns, fetch_existing_hlcs, fetch_existing_values,
};
use crate::crdt::hlc::hlc_is_newer;
use crate::crdt::scanner::row_key::row_key_json;
use crate::db::error::DatabaseError;
use crate::error::Result;

pub(crate) use round::MergeOnDeleteOutcome;
pub(super) use round::{without_skipped, Merges, SkippedRows};

/// Merges the row `plan` writes with `holder`, the stored row it collides
/// with on a merge index, and makes `plan` write into the survivor. The
/// rest of the merge runs when the round ends ([`Merges::finish`]).
/// Returns `false` when nothing of `plan` is left to write, every incoming
/// cell being older than the survivor's.
pub(super) fn merge_collision(
    tx: &Transaction<'_>,
    merges: &mut Merges,
    plan: &mut PlannedWrite<'_>,
    holder: &str,
    outcome: &mut ApplyOutcome,
) -> Result<bool> {
    let incoming = planned_row_key(plan)?;
    let incoming_survives = incoming.as_bytes() < holder.as_bytes();
    let (merged, survivor) = if incoming_survives {
        (parse_key(holder)?, parse_key(&incoming)?)
    } else {
        (parse_key(&incoming)?, parse_key(holder)?)
    };
    outcome.report.merged += 1;
    merges.note(&plan.row_hlc);
    // Capture both original rows before moving any cells. The incoming
    // values may describe either side and must stay with their own key.
    // The survivor's key can itself merge on when the merged row's cells
    // collide with a third row under it.
    let landed = merges.absorb(tx, plan.table_name, &merged, &survivor, &[])?;
    let retargeted = landed.as_ref().is_some_and(|key| *key != survivor);
    let survivor = landed.unwrap_or(survivor);
    merges.remember_incoming_values(
        plan.table_name,
        &merged,
        &plan.row_pks,
        &plan.schema,
        &plan.staged,
    )?;
    if !incoming_survives || retargeted {
        let (where_clause, pk_values) =
            build_pk_where_from_map(&survivor).ok_or_else(|| unusable(holder))?;
        plan.row_pks = survivor.clone();
        plan.where_clause = where_clause;
        plan.pk_values = pk_values;
        plan.into_survivor = true;
    }
    if incoming_survives && retargeted {
        let incoming = parse_key(&incoming)?;
        merges.merged(plan.table_name, incoming, survivor.clone(), true);
    }
    merges.merged(plan.table_name, merged, survivor, true);
    replan(tx, plan, outcome)
}

/// Selects `plan`'s columns again against the row it now writes: a column
/// no newer than the stored one is stale. Returns `false` if none is left.
fn replan(
    tx: &Transaction<'_>,
    plan: &mut PlannedWrite<'_>,
    outcome: &mut ApplyOutcome,
) -> Result<bool> {
    let existing = fetch_existing_hlcs(tx, plan.table_name, &plan.where_clause, &plan.pk_values)?;
    plan.exists = existing.is_some();
    let (row_hlc, column_hlcs) = existing.unwrap_or_default();
    let mut column_hlcs = cell_hlcs(&data_columns(&plan.schema), &row_hlc, column_hlcs);
    let values = fetch_existing_values(
        tx,
        plan.table_name,
        &plan.where_clause,
        &plan.pk_values,
        plan.staged
            .iter()
            .map(|staged| staged.change.column_name.clone()),
    )?;
    plan.staged.retain(|staged| {
        let stored = column_hlcs
            .get(&staged.change.column_name)
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let newer = cell_wins(
            &staged.change.hlc_timestamp,
            &staged.value,
            stored,
            values
                .get(&staged.change.column_name)
                .unwrap_or(&rusqlite::types::Value::Null),
        );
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

pub(super) fn parse_key(key: &str) -> Result<Map<String, JsonValue>> {
    serde_json::from_str(key).map_err(|_| unusable(key).into())
}

pub(super) fn unusable(key: &str) -> DatabaseError {
    DatabaseError::ValidationError {
        reason: format!("unusable row key {key} in a merge"),
    }
}
