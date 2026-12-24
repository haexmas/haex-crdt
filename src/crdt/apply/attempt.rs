//! Writes the groups a call does not hold beforehand, holding whole groups
//! whose row fails a constraint (spec 002, research R2).
//!
//! The write phases run inside a savepoint. When the policy answers
//! [`super::ConstraintDecision::Hold`] for a row, the attempt stops, rolls
//! back to the savepoint, holds every group with a change in that row (one
//! row can be built by several groups), holds the later groups of their
//! scopes, and runs again without them. Each round removes at least one
//! group, so the loop ends; when nothing fails it is one round.
//!
//! A group the first pass would hold gets a second pass instead: once the
//! rest of the call's groups have landed, the held ones run again, by
//! themselves, in the same attempt. Their row can fail only because of a
//! write the rest of the call makes later in its phases: an update to a row
//! the call deletes runs before the deletes fan out, so it can collide with
//! a `UNIQUE` value a row still holds that the call deletes too, even one
//! its own group deletes. By themselves, those deletes fan out first. What
//! the second pass refuses is held, for good in this call.

use std::collections::HashSet;

use rusqlite::Transaction;
use uuid::Uuid;

use crate::crdt::apply::delete_propagation::{
    canonical_row_key, collect_inbound_delete_log_ids, collect_inbound_delete_targets,
    load_delete_shadow_map, merge_delete_ids, propagate_deleted_rows_to_target_tables,
    stored_row_identity,
};
use crate::crdt::apply::grouping::group_by_row_key_hlc_ordered;
use crate::crdt::apply::merge::{without_skipped, Merges, SkippedRows};
use crate::crdt::apply::phase::run_phase;
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::LocalWriteKind;
use crate::crdt::apply::report::{ApplyOutcome, ConstraintKind, RowWriteKind};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::classify::{Candidate, Held};
use crate::crdt::hold::HeldReason;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};

const BEGIN_ATTEMPT: &str = "SAVEPOINT haex_apply_attempt";
const END_ATTEMPT: &str = "RELEASE SAVEPOINT haex_apply_attempt";
const UNDO_ATTEMPT: &str = "ROLLBACK TO SAVEPOINT haex_apply_attempt";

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
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    ready: &mut Vec<Candidate>,
    held: &mut Vec<Held>,
    budget: &mut Budget,
) -> Result<(ApplyOutcome, Option<String>)> {
    // The groups the first pass would hold, for one more run once the rest
    // has landed; see the module docs.
    let mut second: Vec<Candidate> = Vec::new();
    // Rows the policy skips for a write a merge could not make.
    let mut skipped = SkippedRows::default();
    let may_clear = policy.local_signer(LocalWriteKind::UniqueClear).is_some();
    loop {
        tx.prepare_cached(BEGIN_ATTEMPT)?.execute([])?;
        let mut outcome = ApplyOutcome::default();
        let mut max_accepted_hlc = None;
        let mut holds = Vec::new();
        let mut merges = Merges::new(may_clear);
        let mut written = run_phases(
            tx,
            hlc_service,
            policy,
            ready,
            &skipped,
            &mut merges,
            &mut outcome,
            &mut max_accepted_hlc,
            &mut holds,
        );
        let mut refusal = merges.take_refusal();
        let second_pass =
            written.is_ok() && holds.is_empty() && refusal.is_none() && !second.is_empty();
        if second_pass {
            merges = Merges::new(may_clear);
            written = run_phases(
                tx,
                hlc_service,
                policy,
                &second,
                &skipped,
                &mut merges,
                &mut outcome,
                &mut max_accepted_hlc,
                &mut holds,
            );
            refusal = merges.take_refusal();
        }
        if written.is_ok() && holds.is_empty() && refusal.is_none() {
            tx.prepare_cached(END_ATTEMPT)?.execute([])?;
            ready.append(&mut second);
            return Ok((outcome, max_accepted_hlc));
        }
        tx.execute_batch(UNDO_ATTEMPT)?;
        tx.execute_batch(END_ATTEMPT)?;
        written?;
        if let Some(refusal) = refusal {
            let attempted = if second_pass { &second } else { &*ready };
            if !refusal.decide(tx, policy, attempted, &mut holds, &mut skipped)? {
                continue;
            }
        }
        if second_pass {
            hold_rows(tx, &holds, &mut second, held, budget)?;
        } else {
            let before: HashSet<(Uuid, String)> = held.iter().map(group_key).collect();
            hold_rows(tx, &holds, ready, held, budget)?;
            let (new, old): (Vec<Held>, Vec<Held>) = std::mem::take(held)
                .into_iter()
                // A second pass must not write past a stored group this call
                // refused: that one is no longer among the retried ones.
                .partition(|h| {
                    !before.contains(&group_key(h)) && !budget.behind_refused_head(&h.candidate)
                });
            *held = old;
            for hold in new {
                budget.release(&hold);
                second.push(hold.candidate);
            }
        }
        // A group refused in either pass puts the later groups of its origin
        // behind it in both lists.
        budget.enforce(ready, held);
        budget.enforce(&mut second, held);
    }
}

fn group_key(held: &Held) -> (Uuid, String) {
    (held.candidate.origin, held.candidate.hlc.clone())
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
    let mut made_progress = false;
    for hold in holds {
        let key = canonical_row_key(&hold.table_name, &hold.row_pks).ok_or_else(|| {
            Error::from(DatabaseError::ValidationError {
                reason: format!(
                    "held apply attempt has invalid row identity for {} row {}",
                    hold.table_name, hold.row_pks
                ),
            })
        })?;
        let reason = hold.reason();
        let (writes_row, rest): (Vec<Candidate>, Vec<Candidate>) =
            std::mem::take(ready).into_iter().partition(|candidate| {
                candidate.changes.iter().any(|change| {
                    canonical_row_key(&change.table_name, &change.row_pks).as_ref() == Some(&key)
                })
            });
        *ready = rest;
        made_progress |= !writes_row.is_empty();
        for candidate in writes_row {
            let refetch = candidate.stored_refetch && !candidate.in_batch;
            let received = candidate.in_batch;
            let hold = Held {
                candidate,
                reason: reason.clone(),
                refetch,
                received,
            };
            budget.hold(tx, hold, held)?;
        }
    }
    if !made_progress {
        return Err(Error::from(DatabaseError::ValidationError {
            reason: "held apply attempt made no progress".to_string(),
        }));
    }
    let mut kept = Vec::with_capacity(ready.len());
    for candidate in std::mem::take(ready) {
        match budget.after_held(&candidate, held) {
            Some(reason) => {
                let refetch = candidate.stored_refetch && !candidate.in_batch;
                let received = candidate.in_batch;
                budget.hold(
                    tx,
                    Held {
                        candidate,
                        reason,
                        refetch,
                        received,
                    },
                    held,
                )?;
            }
            None => kept.push(candidate),
        }
    }
    *ready = kept;
    budget.enforce(ready, held);
    Ok(())
}

/// The three write phases of one round over the `ready` candidates' changes,
/// in their HLC order; see the engine's module docs.
#[allow(clippy::too_many_arguments)]
fn run_phases(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    ready: &[Candidate],
    skipped: &SkippedRows,
    merges: &mut Merges,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<()> {
    let row_groups = group_by_row_key_hlc_ordered(
        without_skipped(ready, skipped, outcome),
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
        hlc_service,
        policy,
        &log_groups,
        &log_shadow,
        merges,
        outcome,
        max_accepted_hlc,
        holds,
    )?;
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    let inbound_delete_ids =
        collect_inbound_delete_log_ids(ready.iter().flat_map(|c| c.indexed()), outcome);
    let delete_targets = collect_inbound_delete_targets(tx, &inbound_delete_ids)?;
    let shadow = load_delete_shadow_map(tx)?;
    let delete_target_rows: HashSet<(String, String)> = delete_targets
        .keys()
        .filter_map(|(table_name, row_pks)| stored_row_identity(tx, table_name, row_pks))
        .collect();
    let (target_updates, remaining_groups): (Vec<_>, Vec<_>) =
        data_groups
            .into_iter()
            .partition(|((table_name, row_pks), _)| {
                canonical_row_key(table_name, row_pks)
                    .is_some_and(|key| delete_targets.contains_key(&key))
                    || stored_row_identity(tx, table_name, row_pks)
                        .is_some_and(|row| delete_target_rows.contains(&row))
            });

    // A delete whose row this batch does not update depends on no write of
    // the batch: it fans out first, so the UNIQUE values it releases are
    // free for the updates below. Rows are compared as the table stores
    // them, so a key spelt differently but equal under the table's
    // collation or affinity counts as the updated row. Every other inbound
    // delete fans out after the updates, also one that names no usable
    // row. A delete of a row this store lacks, spelt as no write of the
    // batch is, fans out last: only a write spelling the row differently
    // can create it, and the delete must then meet that row.
    let updated: HashSet<(String, String)> = target_updates
        .iter()
        .flat_map(|((table_name, row_pks), _)| {
            [
                canonical_row_key(table_name, row_pks),
                stored_row_identity(tx, table_name, row_pks),
            ]
            .into_iter()
            .flatten()
        })
        .collect();
    let written: HashSet<(String, String)> = remaining_groups
        .iter()
        .filter_map(|((table_name, row_pks), _)| canonical_row_key(table_name, row_pks))
        .collect();
    let mut early_delete_ids: HashSet<String> = HashSet::new();
    let mut last_delete_ids: HashSet<String> = HashSet::new();
    for (key, ids) in &delete_targets {
        let (table_name, row_pks) = key;
        let stored = stored_row_identity(tx, table_name, row_pks);
        let stage = match stored {
            _ if updated.contains(key) => continue,
            Some(row) if updated.contains(&row) => continue,
            Some(_) => &mut early_delete_ids,
            None if written.contains(key) => continue,
            None => &mut last_delete_ids,
        };
        stage.extend(ids.iter().cloned());
    }
    // A merge's delete fans out last, after the batch's writes have brought
    // its survivor: a row it still finds here merges into the survivor
    // before it goes (spec 011, research R4).
    let merge_ids = merge_delete_ids(tx, &inbound_delete_ids)?;
    let can_merge = !merge_ids.is_empty() && policy.local_signer(LocalWriteKind::Merge).is_some();
    early_delete_ids.retain(|id| !merge_ids.contains(id));
    last_delete_ids.extend(merge_ids);
    let late_delete_ids: HashSet<String> = inbound_delete_ids
        .iter()
        .filter(|id| !early_delete_ids.contains(*id) && !last_delete_ids.contains(*id))
        .cloned()
        .collect();
    let mut delivery = None;
    let pending = propagate_deleted_rows_to_target_tables(
        tx,
        hlc_service,
        &early_delete_ids,
        &mut delivery,
        merges,
        can_merge,
        &mut outcome.report,
    )?;
    hold_pending_merge_deletes(pending, holds);
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    // Apply updates to rows targeted by this batch's deletes next. The
    // fan-out then sees their final row HLC and preserves a newer update,
    // including the row's unchanged columns. Other writes wait until the
    // deletes have released any UNIQUE values they may reuse.
    run_phase(
        tx,
        hlc_service,
        policy,
        &target_updates,
        &shadow,
        merges,
        outcome,
        max_accepted_hlc,
        holds,
    )?;
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    let pending = propagate_deleted_rows_to_target_tables(
        tx,
        hlc_service,
        &late_delete_ids,
        &mut delivery,
        merges,
        can_merge,
        &mut outcome.report,
    )?;
    hold_pending_merge_deletes(pending, holds);
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    let shadow = load_delete_shadow_map(tx)?;
    run_phase(
        tx,
        hlc_service,
        policy,
        &remaining_groups,
        &shadow,
        merges,
        outcome,
        max_accepted_hlc,
        holds,
    )?;
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    let pending = propagate_deleted_rows_to_target_tables(
        tx,
        hlc_service,
        &last_delete_ids,
        &mut delivery,
        merges,
        can_merge,
        &mut outcome.report,
    )?;
    hold_pending_merge_deletes(pending, holds);
    if !holds.is_empty() || merges.is_refused() {
        return Ok(());
    }

    // The round's merges point the rows referring to the merged rows at
    // their survivors and log the deletes last, once every row they refer
    // from has landed (spec 011, US2).
    merges.finish(
        tx,
        hlc_service,
        policy,
        max_accepted_hlc.as_deref(),
        outcome,
    )
}

fn hold_pending_merge_deletes(ids: HashSet<String>, holds: &mut Vec<RowHold>) {
    holds.extend(ids.into_iter().map(|id| RowHold {
        table_name: DELETED_ROWS_TABLE.to_string(),
        row_pks: serde_json::json!({"id": id}).to_string(),
        kind: ConstraintKind::Unique,
        write: RowWriteKind::Update,
    }));
}
