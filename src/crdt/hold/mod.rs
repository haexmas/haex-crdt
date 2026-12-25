//! Remote transaction groups the store holds because they cannot apply yet
//! (spec 002).
//!
//! A transaction group is every change of one batch that carries the same
//! HLC. The apply pipeline holds a whole group, never part of one, when a
//! table or column it writes is missing, when its row is incomplete or fails
//! a constraint, when the consumer's [`HoldPolicy`] says so, or when an
//! earlier group of its scope is held. Held groups live in the store's own
//! bookkeeping and are retried by every apply call that can complete them,
//! after every migration, and on request.

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::{ConstraintKind, OpenedConflict};
use crate::crdt::scanner::ColumnChange;
use crate::error::Result;

pub(crate) mod budget;
pub(crate) mod classify;
pub(crate) mod retry;
pub(crate) mod separate;
pub(crate) mod settle;
pub(crate) mod store;

#[cfg(test)]
mod tests;

/// Default byte limit of one hold scope, and of the unscoped groups.
pub const DEFAULT_HOLD_LIMIT_BYTES: usize = 256 * 1024 * 1024;

/// How much the store may hold, as the serialized size of the held changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldLimits {
    /// Limit of each scope a [`HoldPolicy`] names.
    pub per_scope_bytes: usize,
    /// Limit of all groups without a scope together.
    pub unscoped_bytes: usize,
}

impl Default for HoldLimits {
    fn default() -> Self {
        Self {
            per_scope_bytes: DEFAULT_HOLD_LIMIT_BYTES,
            unscoped_bytes: DEFAULT_HOLD_LIMIT_BYTES,
        }
    }
}

/// The consumer's part in holding: which scope a table belongs to, and
/// reasons of its own to keep a group back.
///
/// It is asked whenever a group is classified: on every apply call, on every
/// retry, and in the automatic retry after a migration, which is why it is
/// part of the store's configuration rather than an argument.
pub trait HoldPolicy: Send + Sync {
    /// The scope of `table_name`. Later groups of a scope wait behind a held
    /// one, and each scope has its own limit. `None`: no scope.
    fn scope(&self, table_name: &str) -> Option<String> {
        let _ = table_name;
        None
    }

    /// Whether to hold `group`. `conn` is the transaction the group is
    /// classified in; read from it, never write.
    fn hold(&self, conn: &Connection, group: &GroupView<'_>) -> Result<Option<Hold>> {
        let _ = (conn, group);
        Ok(None)
    }
}

/// The [`HoldPolicy`] that names no scope and holds nothing of its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHoldPolicy;

impl HoldPolicy for NoHoldPolicy {}

/// A [`HoldPolicy`]'s verdict on a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// Keep the group, for the consumer's own reason.
    Reason(String),
    /// Keep the group and request a fresh copy of it: it can never apply as
    /// it is, for example because a local migration renamed a column it
    /// writes.
    Refetch,
}

/// A transaction group as a [`HoldPolicy`] sees it.
#[derive(Debug, Clone, Copy)]
pub struct GroupView<'a> {
    pub origin: Uuid,
    pub hlc: &'a str,
    pub scope: Option<&'a str>,
    pub changes: &'a [ColumnChange],
    /// Whether the group is held already (a retry) or new in this batch.
    pub held: bool,
}

/// What an apply call or a retry may hold, and the policy it asks.
#[derive(Clone, Copy)]
pub struct HoldOptions<'a> {
    pub limits: HoldLimits,
    pub policy: &'a dyn HoldPolicy,
}

static NO_HOLD_POLICY: NoHoldPolicy = NoHoldPolicy;

impl Default for HoldOptions<'_> {
    fn default() -> Self {
        Self {
            limits: HoldLimits::default(),
            policy: &NO_HOLD_POLICY,
        }
    }
}

/// Why a group is held.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeldReason {
    /// A table the group writes does not exist.
    MissingTable(String),
    /// A column the group writes does not exist.
    MissingColumn { table: String, column: String },
    /// The group inserts a row that lacks a cell the table requires.
    IncompleteRow { table: String },
    /// A write of the group failed a constraint other than the one an
    /// incomplete row fails.
    Constraint { table: String, kind: ConstraintKind },
    /// An earlier group of the same scope is held.
    AfterHeld,
    /// The consumer's [`HoldPolicy`] holds it.
    Policy(String),
    /// The consumer's [`HoldPolicy`] asked for a fresh copy.
    Refetch,
    /// A change of the group is signed by a signer the provider does not
    /// know yet. [`crate::Database::retry_held`] verifies it again.
    UnknownSigner,
}

impl HeldReason {
    /// The `reason` and `detail` columns of the held-groups table.
    pub(crate) fn to_columns(&self) -> (&'static str, Option<String>) {
        match self {
            Self::MissingTable(table) => ("missing_table", Some(table.clone())),
            Self::MissingColumn { table, column } => (
                "missing_column",
                Some(serde_json::json!([table, column]).to_string()),
            ),
            Self::IncompleteRow { table } => ("incomplete_row", Some(table.clone())),
            Self::Constraint { table, kind } => (constraint_name(*kind), Some(table.clone())),
            Self::AfterHeld => ("after_held", None),
            Self::Policy(reason) => ("policy", Some(reason.clone())),
            Self::Refetch => ("refetch", None),
            Self::UnknownSigner => ("unknown_signer", None),
        }
    }

    /// Reads back what [`Self::to_columns`] wrote. `None` for anything else.
    pub(crate) fn from_columns(reason: &str, detail: Option<&str>) -> Option<Self> {
        let detail = || detail.map(str::to_string);
        Some(match reason {
            "missing_table" => Self::MissingTable(detail()?),
            "missing_column" => {
                let [table, column]: [String; 2] = serde_json::from_str(detail()?.as_str()).ok()?;
                Self::MissingColumn { table, column }
            }
            "incomplete_row" => Self::IncompleteRow { table: detail()? },
            "after_held" => Self::AfterHeld,
            "policy" => Self::Policy(detail()?),
            "refetch" => Self::Refetch,
            "unknown_signer" => Self::UnknownSigner,
            other => Self::Constraint {
                table: detail()?,
                kind: constraint_kind(other)?,
            },
        })
    }
}

fn constraint_name(kind: ConstraintKind) -> &'static str {
    match kind {
        ConstraintKind::NotNull => "not_null",
        ConstraintKind::Unique => "unique",
        ConstraintKind::PrimaryKey => "primary_key",
        ConstraintKind::Check => "check",
    }
}

fn constraint_kind(name: &str) -> Option<ConstraintKind> {
    Some(match name {
        "not_null" => ConstraintKind::NotNull,
        "unique" => ConstraintKind::Unique,
        "primary_key" => ConstraintKind::PrimaryKey,
        "check" => ConstraintKind::Check,
        _ => return None,
    })
}

/// A transaction group named in an outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRef {
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    pub reason: HeldReason,
}

/// Why a group was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RefusalReason {
    /// The group's hold scope is full. Progress stays below it, so a later
    /// pull sends it again.
    Limit,
    /// A change of the group has no valid signature: a security event.
    /// `change` is the index of the first such change in the batch passed
    /// to the apply call, or `None` when a previously held group was
    /// retried without a batch copy. Progress does not advance from an
    /// unauthenticated delivery stamp.
    Signature { change: Option<usize> },
    /// Cells of a signer the provider does not know were left out beside a
    /// group held from other signers (spec 014); the rest of the delivery is
    /// reported on its own. Progress stays below them, so later pulls send
    /// them again.
    UnknownSigner,
}

/// A group neither applied nor held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    pub reason: RefusalReason,
}

/// What happened to transaction groups in one apply call or retry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupOutcome {
    /// Held now: new groups, and retried ones still blocked, with their
    /// current reason.
    pub held: Vec<GroupRef>,
    /// Held before and applied now; `reason` is the one they were held for.
    pub released: Vec<GroupRef>,
    /// Held before and discarded because every row they write was deleted.
    pub discarded: Vec<GroupRef>,
    /// Refused: their scope is full, a change has no valid signature, or
    /// cells of an unknown signer were left out beside a held group.
    pub refused: Vec<Refused>,
    /// Conflicts that became open on this store during a retry
    /// ([`crate::Database::retry_held`], [`crate::Database::last_retry`]).
    /// An apply call reports them in [`crate::ApplyOutcome::conflicts`]
    /// and leaves this empty.
    pub conflicts: Vec<OpenedConflict>,
}

/// A group a consumer held with its own code before this crate did, for
/// [`crate::Database::import_held`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedGroup {
    /// The group's changes, all with one HLC.
    pub changes: Vec<ColumnChange>,
    pub scope: Option<String>,
    pub reason: HeldReason,
    /// Marked for a fresh copy (see [`Hold::Refetch`]).
    pub refetch: bool,
}

/// A held group, as [`crate::Database::held_groups`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldGroup {
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    pub reason: HeldReason,
    /// Serialized size of its changes, the measure of [`HoldLimits`].
    pub bytes: usize,
    /// The tables it writes.
    pub tables: Vec<String>,
    /// Whether it is marked for a fresh copy.
    pub refetch: bool,
}
