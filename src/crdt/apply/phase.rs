//! One apply phase: plan every row group, write each plan, and retry the
//! writes a UNIQUE or PRIMARY KEY constraint refused.
//!
//! Row groups run in HLC order, but a UNIQUE value can still be held by a
//! row whose own change comes later in the same phase: a peer moved B's
//! name away and gave A B's old name, and only A's and B's latest changes
//! arrive. A's write fails until B's has landed. So a refused write waits
//! until the phase's other rows are written, then runs again, round after
//! round while a round lands at least one write. Only a write that still
//! fails then gets one more chance: a UNIQUE collision with a row another
//! store wrote is decided by LWW ([`super::unique`]). Only a write that
//! still fails goes to [`ApplyPolicy::on_constraint`]. NOT NULL and CHECK
//! depend on the row alone and go to the hook at once. A collision on a
//! merge index instead merges the two rows ([`super::merge`]).
//!
//! Within a phase no other group writes the same row, so a retried write
//! carries the same LWW decision it was planned with.

use std::str::FromStr;

use rusqlite::Transaction;
use serde_json::Value as JsonValue;
use uhlc::Timestamp;

use crate::crdt::apply::attempt::RowHold;
use crate::crdt::apply::conflict;
use crate::crdt::apply::delete_propagation::DeleteShadowMap;
use crate::crdt::apply::engine::plan_row_group;
use crate::crdt::apply::local_write::LocalStamp;
use crate::crdt::apply::merge::{self, Merges};
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::{
    ConstraintDecision, LocalWriteKind, RowWrite, WrittenColumn,
};
use crate::crdt::apply::report::{
    ApplyOutcome, ConstraintKind, ConstraintViolation, RowWriteKind, SkipReason, SkippedChange,
};
use crate::crdt::apply::row::StagedColumn;
use crate::crdt::apply::unique::{self, Cleared, Resolution};
use crate::crdt::apply::write::{
    classify_constraint, rollback_row_savepoint, write_insert, write_update, WriteOutcome,
};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::classify::Candidate;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::ColumnInfo;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};

/// A row group: its `(table, row_pks)` key and its changes with their batch
/// index, in HLC order.
pub(super) type RowGroup<'a> = ((String, String), Vec<(usize, &'a ColumnChange)>);

/// A row group's write after core selection, ready to run and to run again.
pub(super) struct PlannedWrite<'g> {
    pub table_name: &'g str,
    pub row_pks_json: &'g str,
    pub row_pks: serde_json::Map<String, JsonValue>,
    pub schema: Vec<ColumnInfo>,
    pub staged: Vec<StagedColumn<'g>>,
    pub column_hlcs_json: String,
    pub row_hlc: String,
    /// Nullable UNIQUE-index columns cleared by LWW that were not part of
    /// the incoming group and therefore are not in `staged`.
    pub unique_clear_columns: Vec<String>,
    pub where_clause: String,
    pub pk_values: Vec<JsonValue>,
    pub exists: bool,
    pub has_sigs_column: bool,
    /// Whether the write goes to the survivor of a merge in place of the
    /// merged row it named; its cells are signed again once it lands.
    pub into_survivor: bool,
}

/// A write a constraint refused, with the error and its classification.
struct Refused<'g> {
    plan: PlannedWrite<'g>,
    error: rusqlite::Error,
    kind: ConstraintKind,
}

/// Plans and writes every group of one phase; see the module docs.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_phase<'g>(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    groups: &'g [RowGroup],
    shadow: &DeleteShadowMap,
    merges: &mut Merges,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<()> {
    let mut refused: Vec<Refused<'g>> = Vec::new();
    for ((table_name, row_pks_json), group) in groups {
        let Some(plan) =
            plan_row_group(tx, policy, table_name, row_pks_json, group, shadow, outcome)?
        else {
            continue;
        };
        let attempted = attempt(tx, policy, plan, merges, outcome, max_accepted_hlc, holds)?;
        refused.extend(attempted.refused());
        if !holds.is_empty() || merges.is_refused() {
            return Ok(());
        }
    }

    while !refused.is_empty() {
        let before = refused.len();
        let mut still = Vec::with_capacity(before);
        for Refused { plan, .. } in refused {
            let attempted = attempt(tx, policy, plan, merges, outcome, max_accepted_hlc, holds)?;
            still.extend(attempted.refused());
        }
        refused = still;
        if refused.len() == before {
            break;
        }
    }

    for refused in refused {
        let refused = match refused.kind {
            ConstraintKind::Unique => resolve_unique(
                tx,
                hlc_service,
                policy,
                refused,
                merges,
                outcome,
                max_accepted_hlc,
                holds,
            )?,
            _ => Some(refused),
        };
        if merges.is_refused() {
            return Ok(());
        }
        if let Some(Refused { plan, error, kind }) = refused {
            report_refused(tx, policy, &plan, error, kind, outcome, holds)?;
        }
    }
    Ok(())
}

/// How many collisions one write may resolve: one per UNIQUE index it can
/// collide on, so a table's handful of indexes is far below it.
const MAX_UNIQUE_RESOLUTIONS: usize = 16;

/// Resolves the UNIQUE collisions that refused `refused` by LWW, or by a
/// merge on a merge index, and writes it again. Returns the write if a
/// collision is left that neither can decide, for the policy to handle.
#[allow(clippy::too_many_arguments)]
fn resolve_unique<'g>(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    mut refused: Refused<'g>,
    merges: &mut Merges,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<Option<Refused<'g>>> {
    if !refused.plan.has_sigs_column {
        return Ok(Some(refused));
    }
    let mut cleared = Cleared::default();
    for _ in 0..MAX_UNIQUE_RESOLUTIONS {
        let mut crossed = None;
        let (plan_table, plan_pks) = (refused.plan.table_name, refused.plan.row_pks_json);
        match unique::resolve(tx, &refused.plan, &mut cleared)? {
            Resolution::Unresolved => return Ok(Some(refused)),
            Resolution::Cleared => {
                if policy.local_signer(LocalWriteKind::UniqueClear).is_none() {
                    return Ok(Some(refused));
                }
                cleared.stage(&mut refused.plan);
            }
            Resolution::Crossed(pair) => {
                if policy.local_signer(LocalWriteKind::CrossedClear).is_none() {
                    return Ok(Some(refused));
                }
                // A policy can skip the incoming write. Undo the companion
                // clear in that case, even if the whole attempt commits.
                tx.execute_batch("SAVEPOINT haex_crossed")?;
                match pair.clear(tx, &refused.plan) {
                    Ok(loss) => crossed = Some(loss),
                    Err(error) if error.sqlite_error().and_then(classify_constraint).is_some() => {
                        tx.execute_batch("ROLLBACK TO haex_crossed; RELEASE haex_crossed")?;
                        return Ok(Some(refused));
                    }
                    Err(error) => return Err(error),
                }
                cleared.stage(&mut refused.plan);
            }
            Resolution::Merge { holder } => {
                if policy.local_signer(LocalWriteKind::Merge).is_none() {
                    return Ok(Some(refused));
                }
                merges.set_origin(plan_table, plan_pks, refused.plan.exists);
                let merged =
                    merge::merge_collision(tx, merges, &mut refused.plan, &holder, outcome);
                // Nothing is left to write, or the round is rolled back.
                if merges.guard(merged)? != Some(true) {
                    return Ok(None);
                }
                // Clears were planned for the row that collided. If the
                // merge retargeted the write to another row, those columns
                // must be resolved again against that row before stamping.
                cleared = Cleared::default();
            }
        }
        let plan = refused.plan;
        let result = attempt_inner(tx, policy, plan, merges, outcome, max_accepted_hlc, holds)?;
        if crossed.is_some() {
            if !matches!(result.0, Attempt::Written) {
                tx.execute_batch("ROLLBACK TO haex_crossed")?;
            }
            tx.execute_batch("RELEASE haex_crossed")?;
        }
        match result {
            (Attempt::Written, Some(plan)) => {
                let Some(newest) = &cleared.newest_seen else {
                    return Ok(None);
                };
                let (kind, stamp, stored_loss) = match crossed {
                    Some(loss) => (
                        LocalWriteKind::CrossedClear,
                        LocalStamp::after(
                            tx,
                            hlc_service,
                            cleared.newest_seen.as_deref().expect("two ordered claims"),
                        )?,
                        Some(loss),
                    ),
                    None => (
                        LocalWriteKind::UniqueClear,
                        LocalStamp::after(tx, hlc_service, newest)?,
                        None,
                    ),
                };
                // after_row borrowed the policy mutably. Require the same
                // permission again before committing either side.
                let signer =
                    policy
                        .local_signer(kind)
                        .ok_or_else(|| DatabaseError::ValidationError {
                            reason: "apply policy withdrew its local signer during a UNIQUE clear"
                                .into(),
                        })?;
                let loser_pks = unique::stamp_cleared(tx, signer, &plan, &cleared, &stamp)?;
                if let Some(loss) = stored_loss.as_ref() {
                    loss.stamp(tx, signer, &stamp)?;
                }
                outcome.report.unique_cleared += cleared.columns.len();
                if let Some(loss) = stored_loss {
                    loss.record(tx, signer, plan.table_name, &loser_pks, &stamp, outcome)?;
                }
                conflict::record_conflicts(
                    tx,
                    signer,
                    plan.table_name,
                    &loser_pks,
                    &stamp,
                    cleared.displaced,
                    &mut outcome.conflicts,
                )?;
                return Ok(None);
            }
            (Attempt::Refused(again), _)
                if again.kind == ConstraintKind::Unique && crossed.is_none() =>
            {
                refused = *again;
            }
            (Attempt::Refused(other), _) => return Ok(Some(*other)),
            _ => return Ok(None),
        }
    }
    Ok(Some(refused))
}

/// What became of one write.
enum Attempt<'g> {
    Written,
    /// A UNIQUE or PRIMARY KEY constraint refused it; the phase retries it.
    Refused(Box<Refused<'g>>),
    /// Another constraint refused it, and the policy has decided.
    Reported,
}

impl<'g> Attempt<'g> {
    fn refused(self) -> Option<Refused<'g>> {
        match self {
            Attempt::Refused(refused) => Some(*refused),
            _ => None,
        }
    }
}

/// Runs `plan`'s write. A UNIQUE or PRIMARY KEY refusal comes back for the
/// phase to retry; any other constraint is reported at once, and any other
/// SQL error aborts the batch.
fn attempt<'g>(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    plan: PlannedWrite<'g>,
    merges: &mut Merges,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<Attempt<'g>> {
    Ok(attempt_inner(tx, policy, plan, merges, outcome, max_accepted_hlc, holds)?.0)
}

/// [`attempt`], handing back the plan of a write that landed.
fn attempt_inner<'g>(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    plan: PlannedWrite<'g>,
    merges: &mut Merges,
    outcome: &mut ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
    holds: &mut Vec<RowHold>,
) -> Result<(Attempt<'g>, Option<PlannedWrite<'g>>)> {
    let written = if plan.exists {
        write_update(
            tx,
            plan.table_name,
            &plan.staged,
            &plan.unique_clear_columns,
            &plan.column_hlcs_json,
            &plan.row_hlc,
            &plan.where_clause,
            &plan.pk_values,
            plan.has_sigs_column,
        )?
    } else {
        write_insert(
            tx,
            plan.table_name,
            &plan.schema,
            &plan.row_pks,
            &plan.staged,
            &plan.column_hlcs_json,
            &plan.row_hlc,
            plan.has_sigs_column,
        )?
    };

    let error = match written {
        WriteOutcome::Written => {
            let columns = written_columns(&plan.staged);
            policy.after_row(tx, row_write(&plan, &columns))?;

            // Only now — write and `after_row` both succeeded — does this
            // row's HLCs enter local state and the clock.
            outcome.report.applied += plan.staged.len();
            for s in &plan.staged {
                fold_max_accepted_hlc(max_accepted_hlc, &s.change.hlc_timestamp);
            }
            outcome.conflicts.extend(conflict::received(
                plan.table_name,
                plan.exists,
                &plan.row_pks,
            ));
            merges.written(&plan)?;
            return Ok((Attempt::Written, Some(plan)));
        }
        WriteOutcome::SqlFailure(error) => error,
    };
    let Some(kind) = classify_constraint(&error) else {
        return Err(Error::Sqlite(error));
    };
    rollback_row_savepoint(tx)?;
    if matches!(kind, ConstraintKind::Unique | ConstraintKind::PrimaryKey) {
        return Ok((
            Attempt::Refused(Box::new(Refused { plan, error, kind })),
            None,
        ));
    }
    report_refused(tx, policy, &plan, error, kind, outcome, holds)?;
    Ok((Attempt::Reported, None))
}

/// Hands a refused write to `on_constraint` and records the skip, asks the
/// caller to hold the row, or aborts the batch, as the policy decides.
fn report_refused(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    plan: &PlannedWrite<'_>,
    error: rusqlite::Error,
    kind: ConstraintKind,
    outcome: &mut ApplyOutcome,
    holds: &mut Vec<RowHold>,
) -> Result<()> {
    let violation = ConstraintViolation {
        write: if plan.exists {
            RowWriteKind::Update
        } else {
            RowWriteKind::Insert
        },
        kind,
    };
    let mut columns = written_columns(&plan.staged);
    // The hook sees what was sent, not what a `UNIQUE` clear made of it.
    for (column, staged) in columns.iter_mut().zip(&plan.staged) {
        column.value = staged.sent.as_ref().unwrap_or(column.value);
    }
    match policy.on_constraint(tx, row_write(plan, &columns), violation, &error)? {
        ConstraintDecision::Hold => {
            holds.push(RowHold {
                table_name: plan.table_name.to_string(),
                row_pks: plan.row_pks_json.to_string(),
                kind,
                write: violation.write,
            });
            Ok(())
        }
        ConstraintDecision::SkipRow => {
            outcome.report.skipped_constraint += plan.staged.len();
            for s in &plan.staged {
                outcome.skipped.push(SkippedChange {
                    input_index: s.input_index,
                    reason: SkipReason::Constraint(violation),
                });
            }
            Ok(())
        }
        ConstraintDecision::Abort => Err(Error::Sqlite(error)),
    }
}

fn row_write<'a>(plan: &'a PlannedWrite<'_>, columns: &'a [WrittenColumn<'a>]) -> RowWrite<'a> {
    RowWrite {
        table_name: plan.table_name,
        row_pks_json: plan.row_pks_json,
        row_pks: &plan.row_pks,
        schema: &plan.schema,
        columns,
        row_hlc: &plan.row_hlc,
    }
}

fn written_columns<'a>(staged: &'a [StagedColumn<'a>]) -> Vec<WrittenColumn<'a>> {
    staged
        .iter()
        .map(|s| WrittenColumn {
            input_index: s.input_index,
            change: s.change,
            value: &s.value,
        })
        .collect()
}

/// Folds the delivery stamp of every resend in `ready` the store took in,
/// written or lost to LWW, into `max_accepted_hlc`. A delete this store
/// makes later must order after every resend it has seen, or the store that
/// kept the row reads the delete as older than its queued resend and does
/// not ship the row again (FR-021). A refused change moves the clock no
/// more than it does for its own HLC.
pub(super) fn fold_resend_deliveries(
    ready: &[Candidate],
    outcome: &ApplyOutcome,
    max_accepted_hlc: &mut Option<String>,
) {
    let refused = outcome.refused_indices();
    for (index, change) in ready.iter().flat_map(Candidate::indexed) {
        let Some(delivered_at) = &change.delivered_at else {
            continue;
        };
        // Preflight has parsed every delivery stamp; a held group retried
        // here was preflighted when it arrived.
        if !refused.contains(&index) && Timestamp::from_str(delivered_at).is_ok() {
            fold_max_accepted_hlc(max_accepted_hlc, delivered_at);
        }
    }
}

fn fold_max_accepted_hlc(max_accepted_hlc: &mut Option<String>, hlc: &str) {
    let incoming =
        Timestamp::from_str(hlc).expect("preflight must reject malformed full HLC timestamps");
    let is_newer = match max_accepted_hlc.as_deref() {
        Some(current) => {
            let current = Timestamp::from_str(current)
                .expect("max_accepted_hlc must contain a valid HLC timestamp");
            incoming > current
        }
        None => true,
    };
    if is_newer {
        *max_accepted_hlc = Some(hlc.to_string());
    }
}
