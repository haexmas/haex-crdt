//! Outcome counters returned by [`super::apply_remote_changes`]. Reset per
//! call — no cumulative state.
//!
//! The engine's write loop is skip-heavy by design: LWW losers, deletes that
//! shadow inserts, reserved or `_no_sync` columns — each has its own counter so consumers can log the shape of a sync round and
//! tell "5 rows moved" apart from "5 rows dropped for schema drift".
//!
//! [`ApplyOutcome`] wraps [`ApplyReport`] with per-change detail: every
//! skipped [`crate::ColumnChange`] is named by its index in the original,
//! unfiltered batch, plus why it was skipped. The counters stay the
//! log-friendly aggregate; `skipped` is the new indexed detail a consumer
//! needs to correlate a skip back to its own bookkeeping (e.g. a recovery
//! marker keyed by row identity).

use crate::crdt::apply::conflict::OpenedConflict;
use crate::crdt::hold::GroupOutcome;

/// Per-call apply outcome. All fields count individual `ColumnChange` records
/// unless noted otherwise.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// Column writes actually applied (INSERT or UPDATE landed a value).
    pub applied: usize,
    /// LWW losers: incoming HLC was not strictly newer than the stored HLC
    /// for the same column, so the local value stays.
    pub skipped_stale: usize,
    /// Inserts shadowed by a delete-log entry at the same or newer HLC —
    /// applying would resurrect a deleted row, so we skip.
    pub skipped_shadowed_by_delete: usize,
    /// Column referred to a local table that does not carry the CRDT
    /// metadata columns, so it is not synced here.
    pub skipped_missing_crdt_metadata: usize,
    /// Column belonged to a row whose `row_pks` names no single local row;
    /// see [`SkipReason::InvalidRowIdentity`].
    pub skipped_invalid_row_identity: usize,
    /// Column carried a `_no_sync` name, which the local scanner would never
    /// ship (a misconfigured peer, or one predating the column-level rule),
    /// whether or not the column exists locally.
    /// The crate's own metadata columns carry that suffix too but are
    /// counted under [`Self::skipped_reserved_column`], which is checked
    /// first.
    pub skipped_no_sync_column: usize,
    /// Column named something the crate owns the value of: one of its three
    /// structural metadata columns, or a primary key (row identity comes
    /// from `row_pks`). Unlike [`Self::skipped_no_sync_column`] this points
    /// at a badly broken peer or an attack, not at misconfiguration.
    pub skipped_reserved_column: usize,
    /// Column this store dropped and has not added again: the sender still
    /// has it, the value has no place here (spec 014).
    pub skipped_dropped_column: usize,
    /// Delete-log entries whose target row is newer locally (resurrection
    /// check) and therefore NOT propagated into a DELETE.
    pub skipped_delete_target_newer: usize,
    /// Row- or column-level skip decided by the [`super::ApplyPolicy`]:
    /// [`super::RowDecision::Skip`] (whole row, every still-eligible column)
    /// or [`super::ColumnDecision::Skip`] (one column).
    pub skipped_policy: usize,
    /// A row's INSERT or UPDATE failed a NOT NULL, UNIQUE, PRIMARY KEY or
    /// CHECK constraint and the policy's [`super::ApplyPolicy::on_constraint`]
    /// returned [`super::ConstraintDecision::SkipRow`]. See
    /// [`SkipReason::Constraint`] in `skipped` for which write and kind.
    pub skipped_constraint: usize,
    /// A column-accepting decision lost to a change with a newer HLC on the
    /// same column within the same call. Distinct from
    /// [`Self::skipped_stale`], which counts a loss against the value already
    /// persisted from a previous call.
    pub skipped_superseded_in_batch: usize,
    /// Changes of transaction groups held after the call: new ones, and
    /// retried ones still blocked (see [`ApplyOutcome::groups`]).
    pub held: usize,
    /// Changes of groups held before and applied by this call. Their
    /// writes are also counted in [`Self::applied`] and the skip counters.
    pub released: usize,
    /// Changes of held groups discarded because every row they write was
    /// deleted.
    pub discarded: usize,
    /// Changes neither applied nor held that a later pull sends again:
    /// those of groups refused because their hold scope is full, and cells
    /// of an unknown signer left out beside a held group.
    pub refused: usize,
    /// Changes of groups refused because a change of the group has no valid
    /// signature. Progress passes them; nothing sends them again.
    pub refused_signature: usize,
    /// Cells this call set to `NULL` to end a collision on a `UNIQUE`
    /// index, because the store already held the newer claim on the value.
    /// Each clear is stamped as a local write: the next scan ships it. The
    /// incoming changes of those cells still count in [`Self::applied`].
    pub unique_cleared: usize,
    /// Rows this call merged into a survivor: rows that collided on a
    /// merge index (`_merge`), and rows a received merge's delete found
    /// here. The moved cells, the rewritten references and the merged
    /// rows' deletes are local writes the next scan ships.
    pub merged: usize,
}

/// [`ApplyReport`] plus the indexed detail a consumer needs to correlate a
/// skip back to its own bookkeeping. Additive over the plain counters, not a
/// replacement — `report` is unchanged from what `apply_remote_changes`
/// returned before this type existed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub report: ApplyReport,
    pub skipped: Vec<SkippedChange>,
    /// The transaction groups this call held, released, discarded or
    /// refused (spec 002).
    pub groups: GroupOutcome,
    /// Conflicts that became open on this store during this call, detected
    /// here or received (spec 011). A conflict resolved before the call
    /// ends is not among them.
    pub conflicts: Vec<OpenedConflict>,
}

impl ApplyOutcome {
    /// The indices of the changes the policy or the core refused. A change
    /// that only lost LWW (`Stale`, `SupersededInBatch`) is not among them:
    /// the store has seen it and holds that state or a newer one. Neither is
    /// a value for a dropped column, which the store is done with.
    pub(crate) fn refused_indices(&self) -> std::collections::HashSet<usize> {
        self.skipped
            .iter()
            .filter(|skipped| {
                !matches!(
                    skipped.reason,
                    SkipReason::Stale | SkipReason::SupersededInBatch | SkipReason::DroppedColumn
                )
            })
            .map(|skipped| skipped.input_index)
            .collect()
    }
}

/// One skipped `ColumnChange`, named by its position in the original,
/// unfiltered batch passed to `apply_remote_changes` — not the position
/// after any internal reordering or filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkippedChange {
    pub input_index: usize,
    pub reason: SkipReason,
}

/// Why one `ColumnChange` did not land. See [`ApplyReport`]'s fields for the
/// aggregate counter each reason folds into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// The table exists but does not carry both CRDT metadata columns.
    MissingCrdtMetadata,
    /// The row's PK map failed to parse, did not name exactly the table's
    /// PK columns, carried a `null` PK value (which names no single row), or
    /// carried a PK value that cannot be bound (a malformed
    /// `{"$blob_hex":…}` tag).
    InvalidRowIdentity,
    /// The column is one the crate owns the value of (metadata column or a
    /// PK) and a peer may never set directly.
    ReservedColumn,
    /// The column carries a `_no_sync` name, which never ships.
    NoSyncColumn,
    /// The store dropped the column and has not added it again.
    DroppedColumn,
    /// Lost LWW against the value already persisted from a previous call.
    Stale,
    /// Lost LWW against a later change to the same column within this call.
    SupersededInBatch,
    /// An insert was shadowed by a delete-log entry at the same or newer
    /// HLC.
    ShadowedByDelete,
    /// The [`super::ApplyPolicy`] skipped this row or column.
    Policy,
    /// The row's INSERT or UPDATE failed a constraint and the policy chose
    /// to skip the row rather than abort the batch.
    Constraint(ConstraintViolation),
}

/// A constraint the row's own INSERT or UPDATE violated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConstraintViolation {
    /// Which statement failed: an INSERT for a row that did not exist
    /// locally, an UPDATE for one that did.
    pub write: RowWriteKind,
    /// Which kind of constraint it violated.
    pub kind: ConstraintKind,
}

/// The statement the engine ran for a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowWriteKind {
    Insert,
    Update,
}

/// A constraint kind the engine recognises in a failed row write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    NotNull,
    Unique,
    /// Distinct from [`Self::Unique`]: a PK collision means this exact row
    /// already exists, a UNIQUE collision that a different row claims some
    /// business-unique value. SQLite renders both with the same message
    /// text; only the extended error code tells them apart.
    PrimaryKey,
    Check,
}
