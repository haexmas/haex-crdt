//! The columns a transaction stamped and has not signed yet.
//!
//! A transaction the crate opens signs in **deferred** mode: the triggers
//! record every column they stamp here, and the crate signs them together
//! before `COMMIT` ([`super::commit::sign_pending`]). Every other statement
//! signs in **immediate** mode, inside its trigger. The commit hook refuses
//! to commit while a column is still pending, so a path that forgets to
//! sign fails instead of committing unsigned values.

use std::collections::BTreeSet;

/// One stamped column: its table, the canonical key of its row and its
/// name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PendingColumn {
    pub table: String,
    pub row_key: String,
    pub column: String,
}

/// The signing mode of the current transaction and its pending columns.
#[derive(Debug, Default)]
pub(crate) struct SigningState {
    deferred: bool,
    pending: BTreeSet<PendingColumn>,
}

impl SigningState {
    /// Switches the current transaction to deferred signing.
    pub fn defer(&mut self) {
        self.deferred = true;
    }

    pub fn is_deferred(&self) -> bool {
        self.deferred
    }

    /// Records a stamped column. A column stamped twice in one transaction
    /// is pending once: the transaction has one HLC, and the crate signs
    /// the value the row holds at commit.
    pub fn record(&mut self, column: PendingColumn) {
        self.pending.insert(column);
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Hands out the pending columns and forgets them; the mode stays.
    pub fn take(&mut self) -> BTreeSet<PendingColumn> {
        std::mem::take(&mut self.pending)
    }

    /// Back to immediate signing with nothing pending: the end of a
    /// transaction.
    pub fn clear(&mut self) {
        self.deferred = false;
        self.pending.clear();
    }
}
