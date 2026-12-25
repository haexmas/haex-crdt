//! The held-change and progress surface of [`Database`] (spec 002,
//! contracts/api.md).

use std::sync::Arc;

use rusqlite::Connection;

use super::Database;
use crate::crdt::apply::SignatureApplyPolicy;
use crate::crdt::hlc::hlc_origin;
use crate::crdt::hold::store::NewHeld;
use crate::crdt::hold::{retry, store, GroupOutcome, HeldGroup, HoldOptions, ImportedGroup};
use crate::crdt::progress::{self, ProgressVector};
use crate::db::error::DatabaseError;
use crate::error::Result;

/// The result of an automatic retry, as [`Database::last_retry`] returns it.
pub type RetryResult = std::result::Result<GroupOutcome, String>;

impl Database {
    pub(super) fn hold_options(&self) -> HoldOptions<'_> {
        HoldOptions {
            limits: self.inner.hold_limits,
            policy: self.inner.hold_policy.as_ref(),
        }
    }

    /// Retries every held group, scope by scope in HLC order, and reports
    /// what it applied, discarded and still holds.
    pub fn retry_held(&self) -> Result<GroupOutcome> {
        let provider = Arc::clone(&self.inner.signature_provider);
        self.with_locked_conn(|conn| {
            let mut policy = SignatureApplyPolicy::new(provider.as_ref());
            retry::retry_all(conn, &self.inner.hlc, &mut policy, self.hold_options())
        })
    }

    /// The result of the last automatic retry, run after `open`, after
    /// [`Self::apply_migrations`] and after every schema-mode write that
    /// found held groups. Its error is text: a failed retry leaves the groups
    /// held and never fails the write that triggered it.
    pub fn last_retry(&self) -> Option<RetryResult> {
        self.inner
            .last_retry
            .lock()
            .map(|last| last.clone())
            .unwrap_or(None)
    }

    /// Runs the automatic retry on `conn` and keeps its result.
    pub(super) fn retry_after_schema_change(&self, conn: &mut Connection) -> Option<RetryResult> {
        let mut policy = SignatureApplyPolicy::new(self.inner.signature_provider.as_ref());
        let result =
            retry::after_schema_change(conn, &self.inner.hlc, &mut policy, self.hold_options());
        if result.is_some() {
            if let Ok(mut last) = self.inner.last_retry.lock() {
                *last = result.clone();
            }
        }
        result
    }

    /// Every held group, with scope, origin, HLC, reason, size and tables.
    pub fn held_groups(&self) -> Result<Vec<HeldGroup>> {
        self.with_locked_conn(|conn| store::list(conn))
    }

    /// Discards the held groups of `scope` (`None`: the unscoped ones) whose
    /// HLC is at most `up_to`, for instance when the consumer removes what
    /// the scope belongs to. Returns how many were discarded.
    pub fn discard_held(&self, scope: Option<&str>, up_to: &str) -> Result<usize> {
        self.in_transaction(|conn| store::discard(conn, scope, up_to))
    }

    /// The newest HLC received from each origin.
    pub fn progress(&self) -> Result<ProgressVector> {
        self.with_locked_conn(|conn| progress::read(conn))
    }

    /// The progress to report to a peer this store serves: [`Self::progress`],
    /// lowered per origin to just below the oldest group this store holds from
    /// it and below a group refused at its scope's limit that no completed
    /// pull has brought back. Neither
    /// is in the store's tables, so a peer that took the plain progress over
    /// would count it as received without having it, and never ask its origin
    /// for it (spec 008). An origin whose bound has nothing below it (an HLC
    /// of time 0) is left out. Equal to [`Self::progress`] where nothing is
    /// held or refused; it changes nothing. Like the progress it covers
    /// received changes only: add this store's own origin, with its newest
    /// change in the tables served.
    ///
    /// Read it and scan the tables to serve under the same exclusion as the
    /// consumer's writes, so no group is held between the two.
    pub fn served_progress(&self) -> Result<ProgressVector> {
        self.in_transaction(progress::served)
    }

    /// The vector to request from a peer at the start of a pull: the
    /// progress, lowered to just below every held group marked for a fresh
    /// copy and every refused group still awaited. The floors refused groups
    /// set no longer limit progress, but the request for them stays until
    /// [`Self::finish_pull`], so an interrupted pull asks again.
    pub fn begin_pull(&self) -> Result<ProgressVector> {
        self.in_transaction(progress::begin_pull)
    }

    /// Ends a pull: raises each origin to what the peer `served`, unless a
    /// group of it was refused in this pull, ends the requests for refused
    /// groups the peer served up to, and drops the held groups marked for a
    /// fresh copy that their origin passed without bringing one.
    ///
    /// `served` names the peer's own origin too, with the newest change of
    /// its own that it served: [`Self::served_progress`] does not know it, so
    /// the peer adds it. Without it a request for a group of that peer stays
    /// open.
    pub fn finish_pull(&self, served: &ProgressVector) -> Result<()> {
        self.in_transaction(|conn| progress::finish_pull(conn, served))
    }

    /// Stores groups a consumer held with its own code, as if this crate had
    /// held them: they are listed, retried and released like any held group.
    /// Nothing is applied, progress is unchanged (see
    /// [`Self::import_progress`]) and the hold limits do not apply. A group
    /// held already under its origin and HLC is replaced. Returns how many
    /// groups were stored; a group without changes or with more than one
    /// delivery HLC fails the whole import.
    pub fn import_held(&self, groups: Vec<ImportedGroup>) -> Result<usize> {
        self.in_transaction(|conn| {
            for group in &groups {
                let hlc = one_hlc(&group.changes)?;
                let origin = hlc_origin(hlc).unwrap_or_else(uuid::Uuid::nil);
                let held = NewHeld {
                    origin,
                    hlc,
                    scope: group.scope.as_deref(),
                    reason: &group.reason,
                    changes: &group.changes,
                };
                store::put(conn, &held, group.refetch, false)?;
            }
            Ok(groups.len())
        })
    }

    /// Raises the stored progress to `progress`, for a consumer moving its
    /// own bookkeeping into this crate. An origin is never lowered.
    pub fn import_progress(&self, progress: &ProgressVector) -> Result<()> {
        self.in_transaction(|conn| progress::import(conn, progress))
    }

    fn in_transaction<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        self.with_locked_conn(|conn| {
            let tx = conn.transaction().map_err(DatabaseError::from)?;
            let result = f(&tx)?;
            tx.commit().map_err(DatabaseError::from)?;
            Ok(result)
        })
    }
}

/// The one delivery HLC of an imported group's changes: a group is one
/// delivery, held under its delivery origin and HLC.
fn one_hlc(changes: &[crate::crdt::scanner::ColumnChange]) -> Result<&str> {
    let first = changes
        .first()
        .ok_or_else(|| DatabaseError::ValidationError {
            reason: "an imported held group has no changes".to_string(),
        })?;
    if changes
        .iter()
        .any(|c| c.delivery_hlc() != first.delivery_hlc())
    {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "an imported held group mixes HLCs, starting with {}",
                first.delivery_hlc()
            ),
        }
        .into());
    }
    Ok(first.delivery_hlc())
}
