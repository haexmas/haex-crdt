//! Writes the groups a call does not hold beforehand, holding whole groups
//! whose row fails a constraint (spec 002, research R2).
//!
//! The write phases run inside a savepoint. When the policy answers
//! [`super::ConstraintDecision::Hold`] for a row, the attempt stops, rolls
//! back to the savepoint, holds every group with a change in that row (one
//! row can be built by several groups), holds the later groups of their
//! scopes, and runs again without them. Each round removes at least one
//! group, so the loop ends; when nothing fails it is one round.

use rusqlite::Transaction;

use crate::crdt::apply::delete_propagation::{
    canonical_row_key, collect_inbound_delete_log_ids, collect_inbound_delete_targets,
    load_delete_shadow_map, propagate_deleted_rows_to_target_tables,
};
use crate::crdt::apply::grouping::{group_by_hlc_key, group_by_row_key_hlc_ordered};
use crate::crdt::apply::phase::run_phase;
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::report::{ApplyOutcome, ConstraintKind, RowWriteKind};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::classify::{after_held, Candidate, Held};
use crate::crdt::hold::store::row_keys;
use crate::crdt::hold::HeldReason;
use crate::crdt::scanner::ColumnChange;
use crate::error::Result;

const ATTEMPT_SAVEPOINT: &str = "haex_apply_attempt";

/// A row whose write the policy chose to hold.
pub(crate) struct RowHold {
    pub table_name: String,
    pub row_pks: String,
    pub kind: ConstraintKind,
    pub write: RowWriteKind,
}

impl RowHold {
    fn reason(&self) -> HeldReason {
        let table = self.table_name.clone();
        match (self.write, self.kind) {
            (RowWriteKind::Insert, ConstraintKind::NotNull) => HeldReason::IncompleteRow { table },
            (_, kind) => HeldReason::Constraint { table, kind },
        }
    }
}

/// Writes `ready`, moving the groups a constraint holds into `held`.
/// Returns the outcome and the newest HLC written by the last, complete
/// round.
pub(crate) fn write_ready(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    ready: &mut Vec<Candidate>,
    held: &mut Vec<Held>,
    budget: &mut Budget,
) -> Result<(ApplyOutcome, Option<String>)> {
    loop {
        tx.execute_batch(&format!("SAVEPOINT {ATTEMPT_SAVEPOINT}"))?;
        let mut outcome = ApplyOutcome::default();
        let mut max_accepted_hlc = None;
        let mut holds = Vec::new();
        let changes: Vec<(usize, ColumnChange)> = ready
            .iter()
            .flat_map(|c| c.changes.iter().cloned())
            .collect();
        let written = run_phases(
            tx,
            policy,
            changes,
            &mut outcome,
            &mut max_accepted_hlc,
            &mut holds,
        );
        if written.is_ok() && holds.is_empty() {
            tx.execute_batch(&format!("RELEASE SAVEPOINT {ATTEMPT_SAVEPOINT}"))?;
            return Ok((outcome, max_accepted_hlc));
        }
        tx.execute_batch(&format!(
            "ROLLBACK TO SAVEPOINT {ATTEMPT_SAVEPOINT}; RELEASE SAVEPOINT {ATTEMPT_SAVEPOINT}"
        ))?;
        written?;
        hold_rows(tx, &holds, ready, held, budget)?;
    }
}

/// Moves every ready group that writes a held row into `held`, or refuses
/// it when its scope is full, then the ready groups behind a refused one of
/// their origin or a held one of their scope.
fn hold_rows(
    tx: &Transaction<'_>,
    holds: &[RowHold],
    ready: &mut Vec<Candidate>,
    held: &mut Vec<Held>,
    budget: &mut Budget,
) -> Result<()> {
    for hold in holds {
        let Some(key) = canonical_row_key(&hold.table_name, &hold.row_pks) else {
            continue;
        };
        let reason = hold.reason();
        let (writes_row, rest): (Vec<Candidate>, Vec<Candidate>) =
            std::mem::take(ready).into_iter().partition(|candidate| {
                let changes: Vec<ColumnChange> = candidate.plain_changes();
                row_keys(&changes).contains(&key)
            });
        *ready = rest;
        for candidate in writes_row {
            let hold = Held {
                candidate,
                reason: reason.clone(),
                refetch: false,
            };
            budget.hold(tx, hold, held)?;
        }
    }
    budget.enforce(ready, held);
    let mut kept = Vec::with_capacity(ready.len());
    for candidate in std::mem::take(ready) {
        match after_held(&candidate, held) {
            Some(reason) => held.push(Held {
                candidate,
                reason,
                refetch: false,
            }),
            None => kept.push(candidate),
        }
    }
    *ready = kept;
    Ok(())
}

/// The three write phases of one round, see the engine's module docs.
fn run_phases(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    changes: Vec<(usize, ColumnChange)>,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<()> {
    let ordered: Vec<(usize, ColumnChange)> =
        group_by_hlc_key(changes, |(_, c)| c.hlc_timestamp.as_str())
            .into_iter()
            .flat_map(|(_hlc, group)| group.into_iter())
            .collect();
    let all_changes = ordered.clone();
    let row_groups = group_by_row_key_hlc_ordered(
        ordered,
        |(_, c)| (c.table_name.clone(), c.row_pks.clone()),
        |(_, c)| c.hlc_timestamp.as_str(),
    );

    // Delete-log rows land and fan out first, so a delete and an insert
    // reusing its UNIQUE value in one batch cannot collide; the shadow map
    // is reloaded afterwards so it covers the entries just written.
    let (log_groups, data_groups): (Vec<_>, Vec<_>) = row_groups
        .into_iter()
        .partition(|((table_name, _), _)| table_name == DELETED_ROWS_TABLE);

    let log_shadow = load_delete_shadow_map(tx)?;
    run_phase(
        tx,
        policy,
        &log_groups,
        &log_shadow,
        outcome,
        max_accepted_hlc,
        holds,
    )?;
    if !holds.is_empty() {
        return Ok(());
    }

    let inbound_delete_ids = collect_inbound_delete_log_ids(&all_changes, outcome);
    let delete_targets = collect_inbound_delete_targets(tx, &inbound_delete_ids)?;
    let shadow = load_delete_shadow_map(tx)?;
    let (target_updates, remaining_groups): (Vec<_>, Vec<_>) =
        data_groups
            .into_iter()
            .partition(|((table_name, row_pks), _)| {
                canonical_row_key(table_name, row_pks)
                    .is_some_and(|key| delete_targets.contains(&key))
            });

    // Apply updates to rows targeted by this batch's deletes first. The
    // fan-out then sees their final row HLC and preserves a newer update,
    // including the row's unchanged columns. Other writes wait until the
    // deletes have released any UNIQUE values they may reuse.
    run_phase(
        tx,
        policy,
        &target_updates,
        &shadow,
        outcome,
        max_accepted_hlc,
        holds,
    )?;
    if !holds.is_empty() {
        return Ok(());
    }

    propagate_deleted_rows_to_target_tables(tx, &inbound_delete_ids, &mut outcome.report)?;

    let shadow = load_delete_shadow_map(tx)?;
    run_phase(
        tx,
        policy,
        &remaining_groups,
        &shadow,
        outcome,
        max_accepted_hlc,
        holds,
    )
}
