//! Records what one call did with its groups: stores what it holds, removes
//! what it released or discarded, reports what it refused, sets the floors
//! of refused origins and advances authenticated batch progress (spec 002).

use std::cmp::Ordering;
use std::collections::HashSet;

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::{ApplyOutcome, SkipReason};
use crate::crdt::hlc_order;
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::classify::{Candidate, Held};
use crate::crdt::hold::store::{self, NewHeld};
use crate::crdt::hold::{GroupRef, RefusalReason, Refused};
use crate::crdt::progress::{self, ProgressVector};
use crate::error::Result;

/// Stores `held`, removes the retried groups among `written`, and records
/// both in `outcome`. A retried group all of whose changes the delete log
/// shadowed is discarded rather than released: every row it writes was
/// deleted (research R4).
pub(crate) fn settle(
    conn: &Connection,
    written: &[Candidate],
    held: &[Held],
    budget: &Budget,
    outcome: &mut ApplyOutcome,
) -> Result<()> {
    let shadowed: HashSet<usize> = outcome
        .skipped
        .iter()
        .filter(|s| s.reason == SkipReason::ShadowedByDelete)
        .map(|s| s.input_index)
        .collect();
    for candidate in written {
        let Some((id, reason)) = &candidate.stored else {
            continue;
        };
        store::delete(conn, *id)?;
        let group = GroupRef {
            origin: candidate.origin,
            hlc: candidate.hlc.clone(),
            scope: candidate.scope.clone(),
            reason: reason.clone(),
        };
        let all_shadowed = candidate.indices.iter().all(|i| shadowed.contains(i));
        if all_shadowed {
            outcome.report.discarded += candidate.changes.len();
            outcome.report.skipped_shadowed_by_delete -= candidate.changes.len();
            outcome
                .skipped
                .retain(|s| !candidate.indices.contains(&s.input_index));
            outcome.groups.discarded.push(group);
        } else {
            outcome.report.released += candidate.changes.len();
            outcome.groups.released.push(group);
        }
    }
    for Held {
        candidate,
        reason,
        refetch,
        received,
    } in held
    {
        let changes = &candidate.changes;
        let preserve_stored_payload = candidate.in_batch && candidate.stored.is_some() && !received;
        if preserve_stored_payload {
            if let Some((id, _)) = &candidate.stored {
                store::mark_received(conn, *id)?;
            }
        } else {
            store::put(
                conn,
                &NewHeld {
                    origin: candidate.origin,
                    hlc: &candidate.hlc,
                    scope: candidate.scope.as_deref(),
                    reason,
                    changes,
                },
                *refetch,
                *received,
            )?;
        }
        outcome.report.held += changes.len();
        outcome.groups.held.push(GroupRef {
            origin: candidate.origin,
            hlc: candidate.hlc.clone(),
            scope: candidate.scope.clone(),
            reason: reason.clone(),
        });
    }
    for (candidate, change) in &budget.refused_signature {
        // A retained cell with a revoked signer invalidates the stored group,
        // even when a partial replay brought other cells in this batch. An
        // invalid incoming copy leaves the trusted stored payload untouched.
        if let Some((id, _)) = &candidate.stored {
            if change.is_none() {
                store::delete(conn, *id)?;
            } else if candidate.stored_refetch {
                // The peer did answer for this group, so finish_pull must not
                // take the refused copy for none and drop the original.
                store::mark_received(conn, *id)?;
            }
        }
        outcome.report.refused_signature += candidate.changes.len();
        outcome.groups.refused.push(Refused {
            origin: candidate.origin,
            hlc: candidate.hlc.clone(),
            scope: candidate.scope.clone(),
            reason: RefusalReason::Signature { change: *change },
        });
    }
    for candidate in &budget.refused {
        // A replacement that did not fit still counts as a receipt. Otherwise
        // finish_pull could discard the original refetch payload.
        if candidate.stored_refetch {
            if let Some((id, _)) = &candidate.stored {
                store::mark_received(conn, *id)?;
            }
        }
        outcome.report.refused += candidate.changes.len();
        outcome.groups.refused.push(Refused {
            origin: candidate.origin,
            hlc: candidate.hlc.clone(),
            scope: candidate.scope.clone(),
            reason: RefusalReason::Limit,
        });
    }
    for cells in &budget.left_out {
        outcome.report.refused += cells.cells;
        outcome.groups.refused.push(Refused {
            origin: cells.origin,
            hlc: cells.hlc.clone(),
            scope: cells.scope.clone(),
            reason: RefusalReason::UnknownSigner,
        });
    }
    // Floors first: progress stops below a refused group (R5).
    let refused = budget.refused.iter().map(|c| (c.origin, &c.hlc));
    let left_out = budget.left_out.iter().map(|c| (c.origin, &c.hlc));
    for (origin, hlc) in refused.chain(left_out) {
        if origin != Uuid::nil() {
            progress::set_floor(conn, origin, hlc)?;
        }
    }
    let signature_refused_origins: HashSet<Uuid> = budget
        .refused_signature
        .iter()
        .filter(|(candidate, _)| candidate.in_batch)
        .map(|(candidate, _)| candidate.origin)
        .collect();
    progress::advance(
        conn,
        &batch_progress(written, held, &signature_refused_origins),
    )
}

/// Per origin, the newest HLC among written and held batch groups, excluding
/// any origin whose batch contains an invalid signature. Retried groups were
/// counted when they were first held.
fn batch_progress(
    written: &[Candidate],
    held: &[Held],
    signature_refused_origins: &HashSet<Uuid>,
) -> ProgressVector {
    let mut vector = ProgressVector::new();
    let groups = written.iter().chain(held.iter().map(|h| &h.candidate));
    for candidate in groups.filter(|c| {
        c.in_batch && c.origin != Uuid::nil() && !signature_refused_origins.contains(&c.origin)
    }) {
        let newer = vector
            .get(&candidate.origin)
            .is_none_or(|current| hlc_order::compare(&candidate.hlc, current) == Ordering::Greater);
        if newer {
            vector.insert(candidate.origin, candidate.hlc.clone());
        }
    }
    vector
}
