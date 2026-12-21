//! Adapter that lets a [`SignatureProvider`]-based caller keep working
//! unchanged against the widened [`super::ApplyPolicy`] engine — including
//! the `Database` facade.
//!
//! `preflight` runs [`SignatureProvider::on_before_apply`]; `verdicts`
//! verifies every change with [`crate::crdt::apply::verify_all_signatures`],
//! so the engine refuses or holds the groups that do not verify.
//! `prepare_row` accepts every eligible column unconditionally — only
//! groups whose every change verified reach it — and proposes
//! [`SignatureWrite::Replace`] with the change's raw `sig`, reproducing the
//! flat `[column]` replace-or-remove map via the core's generic write.
//!
//! Two inputs a peer can produce legitimately would otherwise abort every
//! retry of the batch and wedge sync:
//!
//! - a value that does not decode (a malformed `{"$blob_hex":…}` tag) skips
//!   that column ([`crate::crdt::apply::SkipReason::Policy`]);
//! - a row whose INSERT or UPDATE violates a constraint is held
//!   ([`super::ConstraintDecision::Hold`]): every transaction group with a
//!   change in that row is kept and retried, so nothing is lost. A NOT NULL
//!   INSERT can fail when a row's columns arrive in separate groups; a
//!   UNIQUE update can fail while another row's competing change has not
//!   arrived yet. The core retries a UNIQUE conflict that a later row in
//!   the same batch resolves, and clears the older of two concurrent
//!   claims on a nullable index itself and merges the rows of a merge
//!   index, signed with this policy's provider as
//!   [`super::ApplyPolicy::local_signer`] (see
//!   [`super::ApplyPolicy::on_constraint`]); what reaches this policy is
//!   held until the value is released or the clear arrives.

use rusqlite::Transaction;

use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::{
    ColumnDecision, ConstraintDecision, RowDecision, RowInput, RowWrite, SignatureWrite,
};
use crate::crdt::apply::preflight::verify_all_signatures;
use crate::crdt::apply::report::ConstraintViolation;
use crate::db::core::ValueConverter;
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider, Verdict};

/// Wraps a [`SignatureProvider`] to drive the engine exactly as
/// `Database::apply_remote_changes` does today.
pub struct SignatureApplyPolicy<'a> {
    provider: &'a dyn SignatureProvider,
}

impl<'a> SignatureApplyPolicy<'a> {
    pub fn new(provider: &'a dyn SignatureProvider) -> Self {
        Self { provider }
    }
}

impl<'a> ApplyPolicy for SignatureApplyPolicy<'a> {
    fn preflight(&mut self, changes: &RemoteChanges) -> Result<()> {
        self.provider.on_before_apply(changes)
    }

    fn verdicts(&mut self, changes: &RemoteChanges) -> Result<Vec<Verdict>> {
        Ok(verify_all_signatures(changes, self.provider))
    }

    fn prepare_row(&mut self, _tx: &Transaction<'_>, row: RowInput<'_>) -> Result<RowDecision> {
        let mut decisions = Vec::with_capacity(row.eligible_indices.len());
        for &idx in row.eligible_indices {
            let change = row.changes[idx].change;
            let Ok(value) = ValueConverter::json_to_rusqlite_value(&change.value) else {
                decisions.push(ColumnDecision::Skip);
                continue;
            };
            decisions.push(ColumnDecision::Accept {
                value,
                signature: SignatureWrite::Replace(change.sig.clone()),
            });
        }
        Ok(RowDecision::Columns(decisions))
    }

    fn local_signer(&self) -> Option<&dyn SignatureProvider> {
        Some(self.provider)
    }

    fn authorizes_core_merges(&self) -> bool {
        true
    }

    fn authorizes_crossed_clears(&self) -> bool {
        true
    }

    fn on_constraint(
        &mut self,
        _tx: &Transaction<'_>,
        _attempted: RowWrite<'_>,
        _violation: ConstraintViolation,
        _error: &rusqlite::Error,
    ) -> Result<ConstraintDecision> {
        Ok(ConstraintDecision::Hold)
    }
}
