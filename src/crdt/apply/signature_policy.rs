//! Adapter that lets a [`SignatureProvider`]-based caller keep working
//! unchanged against the widened [`super::ApplyPolicy`] engine — including
//! the `Database` facade.
//!
//! `preflight` reproduces exactly today's `SignatureProvider`-based
//! preflight sequence: [`SignatureProvider::on_before_apply`] then
//! [`crate::crdt::apply::verify_all_signatures`]. `prepare_row` accepts
//! every eligible column unconditionally — per-column signature
//! verification already ran for the whole batch in `preflight`, exactly as
//! today's write loop never re-checks a signature once preflight has
//! passed — and proposes [`SignatureWrite::Replace`] with the change's raw
//! `sig`, reproducing today's flat `[column]` replace-or-remove map via the
//! core's generic write.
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
//!   the same batch resolves.

use rusqlite::Transaction;

use crate::crdt::apply::policy::{ApplyPolicy, RestampColumn};
use crate::crdt::apply::policy_types::{
    ColumnDecision, ConstraintDecision, RowDecision, RowInput, RowWrite, SignatureWrite,
};
use crate::crdt::apply::preflight::verify_all_signatures;
use crate::crdt::apply::preimage::column_sig_preimage_from_parts;
use crate::crdt::apply::report::ConstraintViolation;
use crate::db::core::ValueConverter;
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider};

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
        self.provider.on_before_apply(changes)?;
        verify_all_signatures(changes, self.provider)?;
        Ok(())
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

    fn on_constraint(
        &mut self,
        _tx: &Transaction<'_>,
        _attempted: RowWrite<'_>,
        _violation: ConstraintViolation,
        _error: &rusqlite::Error,
    ) -> Result<ConstraintDecision> {
        Ok(ConstraintDecision::Hold)
    }

    fn restamp_signature(
        &mut self,
        _tx: &Transaction<'_>,
        column: RestampColumn<'_>,
    ) -> Result<Option<serde_json::Value>> {
        let Some(existing_signature) = column.existing_signature else {
            return Ok(None);
        };
        let preimage = column_sig_preimage_from_parts(
            column.table_name,
            column.row_pks,
            column.column_name,
            column.hlc_timestamp,
            column.value,
        );
        self.provider
            .resign_column(&preimage, existing_signature)
            .map(Some)
    }
}
