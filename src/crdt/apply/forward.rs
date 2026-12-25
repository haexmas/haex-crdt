//! Passing resent values on (spec 014).
//!
//! A resend carries a value that a store pulling from this one may be past
//! already: the scan offers the value under its old clock only. What a
//! resend changed here therefore ships once more as a delivery of this
//! store. A value that changed nothing is not passed on, which ends the
//! exchange: every landing raises a cell in the order all stores share.

use std::collections::HashSet;

use rusqlite::Transaction;
use uhlc::Timestamp;

use crate::crdt::apply::canonical_row_key;
use crate::crdt::apply::report::ApplyOutcome;
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::hold::classify::Candidate;
use crate::crdt::hold::separate::{cell_identity, CellIdentity};
use crate::crdt::resend;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// Queues every resent cell of `ready` that landed, by the resend itself or
/// by the same write shipped beside it under its own HLC. What arrived as one
/// delivery leaves as one, under one new stamp. A cell this call queued
/// itself (a clear, a merge) keeps that delivery, which other cells share;
/// `before` is the store's clock from before the call wrote anything.
pub(super) fn forward_resends(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    ready: &[Candidate],
    outcome: &ApplyOutcome,
    before: Option<&Timestamp>,
) -> Result<()> {
    let resends = |candidate: &Candidate| {
        let mut changes = candidate.changes.iter();
        changes.any(|change| change.delivered_at.is_some())
    };
    if !ready.iter().any(resends) {
        return Ok(());
    }
    let before = before.map(ToString::to_string).unwrap_or_default();
    let skipped: HashSet<usize> = outcome.skipped.iter().map(|s| s.input_index).collect();
    let landed: HashSet<CellIdentity> = ready
        .iter()
        .flat_map(Candidate::indexed)
        .filter(|(index, _)| !skipped.contains(index))
        .map(|(_, change)| cell_identity(change))
        .collect();
    for candidate in ready {
        let mut delivery: Option<String> = None;
        for change in &candidate.changes {
            if change.delivered_at.is_none() || !landed.contains(&cell_identity(change)) {
                continue;
            }
            let canonical = canonical_row_key(&change.table_name, &change.row_pks);
            let row_key = canonical.as_ref().map_or(&change.row_pks, |(_, key)| key);
            let queued = resend::delivery_of(tx, &change.table_name, row_key, &change.column_name)?;
            if queued.is_some_and(|queued| hlc_is_newer(&queued, &before)) {
                continue;
            }
            if delivery.is_none() {
                let stamp = hlc_service
                    .new_timestamp_and_persist(tx)
                    .map_err(DatabaseError::from)?;
                delivery = Some(stamp.to_string());
            }
            resend::queue_local_write(
                tx,
                &change.table_name,
                row_key,
                &change.column_name,
                delivery.as_deref().unwrap_or_default(),
            )?;
        }
    }
    Ok(())
}
