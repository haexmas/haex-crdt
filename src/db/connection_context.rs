//! Per-connection state for transaction-scoped CRDT operations.
//!
//! Holds the HLC timestamp that is shared across all writes inside a single
//! SQLite transaction, plus a `write_pending` guard. The slot is reset by the
//! connection's commit_hook / rollback_hook so every new transaction (explicit
//! or auto-commit) starts fresh.
//!
//! The `write_pending` flag prevents a stray read-only `SELECT current_hlc()`
//! from poisoning the HLC of a later write transaction: the cache is only
//! reused when the preupdate_hook has observed at least one row-level
//! INSERT/UPDATE/DELETE in the current transaction.

use crate::crdt::hlc::{HlcError, HlcService};
use crate::crdt::sign::pending::{PendingRow, SigningState};
use crate::crdt::sign::UNSIGNED_MARK_PREFIX;
use crate::db::error::DatabaseError;
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use uhlc::Timestamp;

/// Called with the names of the tables a transaction changed, when that
/// transaction commits. See [`crate::Database::observe_committed_changes`].
pub type ChangeObserver = Arc<dyn Fn(&BTreeSet<String>) + Send + Sync>;

#[derive(Clone)]
pub struct ConnectionContext {
    tx_hlc_slot: Arc<Mutex<Option<Timestamp>>>,
    write_pending: Arc<Mutex<bool>>,
    changed_tables: Arc<Mutex<BTreeSet<String>>>,
    observer: Arc<Mutex<Option<ChangeObserver>>>,
    signing: Arc<Mutex<SigningState>>,
    /// What stands in for a signature while the migrations of an open run;
    /// `None` outside of that.
    unsigned: Arc<Mutex<Option<UnsignedMark>>>,
}

impl ConnectionContext {
    pub fn new() -> Self {
        ConnectionContext {
            tx_hlc_slot: Arc::new(Mutex::new(None)),
            write_pending: Arc::new(Mutex::new(false)),
            changed_tables: Arc::new(Mutex::new(BTreeSet::new())),
            observer: Arc::new(Mutex::new(None)),
            signing: Arc::new(Mutex::new(SigningState::default())),
            unsigned: Arc::new(Mutex::new(None)),
        }
    }

    /// Installs (or, with `None`, removes) the observer told about committed changes.
    pub fn set_observer(&self, observer: Option<ChangeObserver>) {
        if let Ok(mut slot) = self.observer.lock() {
            *slot = observer;
        }
    }

    /// Remembers that `table` changed in the current transaction. Called from the
    /// connection's `preupdate_hook`.
    pub fn record_change(&self, table: &str) {
        // The crate's own bookkeeping (HLC state, dirty marks, migration journals) is no
        // consumer data.
        if table.starts_with("haex_crdt_") || table.starts_with("haex_app_migrations_") {
            return;
        }
        if let Ok(mut tables) = self.changed_tables.lock() {
            if !tables.contains(table) {
                tables.insert(table.to_string());
            }
        }
    }

    /// Hands the tables changed in the current transaction to the observer and forgets them.
    /// Called from the `commit_hook`, so it must never panic: a poisoned mutex or a panicking
    /// observer is swallowed.
    pub fn publish_changes(&self) {
        let changed = match self.changed_tables.lock() {
            Ok(mut tables) => std::mem::take(&mut *tables),
            Err(_) => return,
        };
        if changed.is_empty() {
            return;
        }
        let observer = match self.observer.lock() {
            Ok(slot) => slot.clone(),
            Err(_) => return,
        };
        if let Some(observer) = observer {
            let _ = catch_unwind(AssertUnwindSafe(|| observer(&changed)));
        }
    }

    /// Forgets the tables changed in the current transaction. Called from the `rollback_hook`.
    pub fn discard_changes(&self) {
        if let Ok(mut tables) = self.changed_tables.lock() {
            tables.clear();
        }
    }

    /// Returns the HLC for the current transaction. Before any write, each
    /// call draws a fresh timestamp — read-only probes therefore never pin a
    /// value that a later write transaction could inherit. Once
    /// [`Self::mark_write_pending`] fires from the preupdate_hook, subsequent
    /// calls within the same transaction return the first cached value until
    /// commit or rollback.
    pub fn current_or_new_tx_hlc(&self, hlc_service: &HlcService) -> Result<Timestamp, HlcError> {
        let writes = *self
            .write_pending
            .lock()
            .map_err(|_| HlcError::MutexPoisoned)?;
        let mut slot = self
            .tx_hlc_slot
            .lock()
            .map_err(|_| HlcError::MutexPoisoned)?;
        if writes {
            if let Some(existing) = slot.as_ref() {
                return Ok(*existing);
            }
        }
        let ts = hlc_service.new_timestamp()?;
        *slot = Some(ts);
        Ok(ts)
    }

    /// Signals that a row-level write happened in the current transaction.
    /// Called from the connection's `preupdate_hook` on every INSERT/UPDATE/DELETE
    /// so the next `current_or_new_tx_hlc` call can safely treat the cached
    /// slot as transaction-scoped instead of a stale read-only probe.
    pub fn mark_write_pending(&self) {
        if let Ok(mut w) = self.write_pending.lock() {
            *w = true;
        }
    }

    /// Clears the slot. Called from commit_hook and rollback_hook — must
    /// never panic, so a poisoned mutex is silently ignored (the slot is
    /// unusable anyway and any further `current_or_new_tx_hlc` call surfaces
    /// the error).
    pub fn reset_tx_slot(&self) {
        if let Ok(mut slot) = self.tx_hlc_slot.lock() {
            *slot = None;
        }
        if let Ok(mut w) = self.write_pending.lock() {
            *w = false;
        }
    }
}

/// Signing state of the current transaction (spec 003), see
/// [`crate::crdt::sign::pending`].
impl ConnectionContext {
    /// Switches the transaction the crate is about to run to deferred
    /// signing, until the returned guard drops. The crate signs the pending
    /// columns with [`crate::crdt::sign::commit::sign_pending`] before it
    /// commits.
    pub(crate) fn defer_signing(&self) -> DeferredSigning {
        if let Ok(mut state) = self.signing.lock() {
            state.defer();
        }
        DeferredSigning {
            context: self.clone(),
        }
    }

    /// Records a column a trigger stamped when the transaction signs at
    /// commit, and returns whether it did. A poisoned mutex records, so the
    /// commit hook refuses the commit rather than letting it pass unsigned.
    pub(crate) fn record_stamp_if_deferred(
        &self,
        table: &str,
        column: &str,
        hlc: Option<&str>,
        pk: &[(&str, rusqlite::types::ValueRef<'_>)],
    ) -> Result<bool, crate::db::error::DatabaseError> {
        let mut state = match self.signing.lock() {
            Ok(state) if !state.is_deferred() => return Ok(false),
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.record_stamp(table, column, hlc, pk)?;
        Ok(true)
    }

    pub(crate) fn take_pending(&self) -> Vec<PendingRow> {
        match self.signing.lock() {
            Ok(mut state) => state.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }

    /// Starts noting what the next statement stamps, so that a failure can
    /// take exactly that back. Costs nothing that grows with the
    /// transaction (spec 006).
    pub(crate) fn begin_statement_signing(&self) {
        self.with_signing(SigningState::begin_statement);
    }

    /// Keeps what the statement stamped: it succeeded.
    pub(crate) fn end_statement_signing(&self) {
        self.with_signing(SigningState::end_statement);
    }

    /// Takes back and returns what the failed statement stamped since
    /// [`Self::begin_statement_signing`].
    pub(crate) fn undo_statement_signing(&self) -> Vec<PendingRow> {
        let mut taken = Vec::new();
        self.with_signing(|state| taken = state.undo_statement());
        taken
    }

    pub(crate) fn restore_stamps(&self, rows: Vec<PendingRow>) {
        self.with_signing(|state| state.restore(rows));
    }

    fn with_signing(&self, f: impl FnOnce(&mut SigningState)) {
        match self.signing.lock() {
            Ok(mut state) => f(&mut state),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        }
    }

    /// Captures the whole pending-signature set before a schema statement,
    /// which can rename a pending table, so that its failure can restore it.
    /// Ordinary statements use [`Self::begin_statement_signing`]: a copy per
    /// statement would make a bulk write quadratic.
    pub(crate) fn snapshot_signing(&self) -> SigningState {
        match self.signing.lock() {
            Ok(state) => state.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Restores the snapshot of [`Self::snapshot_signing`] after a schema
    /// statement rolled back.
    pub(crate) fn restore_signing(&self, snapshot: SigningState) {
        match self.signing.lock() {
            Ok(mut state) => *state = snapshot,
            Err(poisoned) => *poisoned.into_inner() = snapshot,
        }
    }

    pub(crate) fn rename_pending_table(&self, old: &str, new: &str) {
        match self.signing.lock() {
            Ok(mut state) => state.rename_table(old, new),
            Err(poisoned) => poisoned.into_inner().rename_table(old, new),
        }
    }

    /// [`SigningState::rename_column`] on this connection's pending state.
    pub(crate) fn rename_pending_column(&self, table: &str, old: &str, new: &str) {
        match self.signing.lock() {
            Ok(mut state) => state.rename_column(table, old, new),
            Err(poisoned) => poisoned.into_inner().rename_column(table, old, new),
        }
    }

    /// Forgets a dropped column; see [`SigningState::drop_column`].
    pub(crate) fn drop_pending_column(&self, table: &str, column: &str) {
        match self.signing.lock() {
            Ok(mut state) => state.drop_column(table, column),
            Err(poisoned) => poisoned.into_inner().drop_column(table, column),
        }
    }

    pub(crate) fn remove_pending_for_missing_tables(
        &self,
        conn: &Connection,
    ) -> Result<(), DatabaseError> {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let tables: BTreeSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|table| table.to_ascii_lowercase())
            .collect();
        let mut state = match self.signing.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.retain_tables(|table| tables.contains(&table.to_ascii_lowercase()));
        Ok(())
    }

    /// Whether a stamped column is still unsigned. Called from the
    /// `commit_hook`, so it must never panic.
    pub(crate) fn has_pending_signatures(&self) -> bool {
        match self.signing.lock() {
            Ok(state) => state.has_pending(),
            Err(poisoned) => poisoned.into_inner().has_pending(),
        }
    }

    /// Back to immediate signing with nothing pending. Called at the end of
    /// every transaction; must never panic.
    pub(crate) fn end_signing(&self) {
        match self.signing.lock() {
            Ok(mut state) => state.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }
}

/// What stands in for the signatures an open cannot make yet.
struct UnsignedMark {
    mark: String,
    /// Whether a value was stamped with it since the last
    /// [`ConnectionContext::take_unsigned_mark`].
    used: bool,
}

impl ConnectionContext {
    /// Stamps columns with a mark in place of a signature until the returned
    /// guard drops. The migrations of an open run before the consumer's
    /// bootstrap hook, which may load the signing key. Every migration
    /// records the mark from [`Self::take_unsigned_mark`] before it commits,
    /// and the open signs the marked values after the hook. The mark is new
    /// for every call, so no value from elsewhere carries it.
    pub(crate) fn leave_unsigned(&self) -> LeftUnsigned {
        *lock_or_recover(&self.unsigned) = Some(UnsignedMark {
            mark: format!("{UNSIGNED_MARK_PREFIX}{}", uuid::Uuid::new_v4()),
            used: false,
        });
        LeftUnsigned {
            context: self.clone(),
        }
    }

    /// The mark to store in place of a signature while columns are left
    /// unsigned.
    pub(crate) fn unsigned_mark(&self) -> Option<String> {
        lock_or_recover(&self.unsigned).as_mut().map(|unsigned| {
            unsigned.used = true;
            unsigned.mark.clone()
        })
    }

    /// The mark, if a value was stamped with it since the last call.
    pub(crate) fn take_unsigned_mark(&self) -> Option<String> {
        let mut unsigned = lock_or_recover(&self.unsigned);
        let unsigned = unsigned.as_mut()?;
        std::mem::take(&mut unsigned.used).then(|| unsigned.mark.clone())
    }
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keeps the connection from signing; see [`ConnectionContext::leave_unsigned`].
#[must_use = "columns are signed again when the guard drops"]
pub(crate) struct LeftUnsigned {
    context: ConnectionContext,
}

impl Drop for LeftUnsigned {
    fn drop(&mut self) {
        *lock_or_recover(&self.context.unsigned) = None;
    }
}

/// Keeps the connection in deferred signing; dropping it ends the mode, also
/// when the transaction failed or held no write (SQLite runs no commit hook
/// for a transaction that wrote nothing).
#[must_use = "deferred signing ends when the guard drops"]
pub(crate) struct DeferredSigning {
    context: ConnectionContext,
}

impl Drop for DeferredSigning {
    fn drop(&mut self) {
        self.context.end_signing();
    }
}

impl Default for ConnectionContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
