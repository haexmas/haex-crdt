# Contract: public API of held changes

The surface a consumer programs against. Names are binding for the plan;
exact generics and lifetimes are settled in the implementation. Every type
below is exported from the crate root.

## Configuration

```rust
pub struct HoldLimits {
    pub per_scope_bytes: usize,   // default 256 MiB
    pub unscoped_bytes: usize,    // default 256 MiB
}

pub trait HoldPolicy: Send + Sync {
    /// The scope a table belongs to; `None` for unscoped.
    fn scope(&self, table_name: &str) -> Option<String> { None }

    /// Asked for every group when it is classified: on apply, on every
    /// retry, also the automatic one after a migration. Read-only view of
    /// the transaction.
    fn hold(&self, conn: &rusqlite::Connection, group: &GroupView<'_>) -> Result<Option<Hold>> { Ok(None) }
}

pub enum Hold {
    /// Keep the group, with the consumer's own reason.
    Reason(String),
    /// Keep the group and request a fresh copy of it (User Story 5).
    Refetch,
}

pub struct GroupView<'a> {
    pub origin: Uuid,
    pub hlc: &'a str,
    pub scope: Option<&'a str>,
    pub changes: &'a [ColumnChange],
    /// Whether the group is already held (a retry) or new in this batch.
    pub held: bool,
}

pub struct NoHoldPolicy;

// DatabaseConfig gains:
//   pub hold_limits: HoldLimits,
//   pub hold_policy: Arc<dyn HoldPolicy>,
```

## Applying

```rust
impl Database {
    /// Unchanged signature. Holds instead of skipping (FR-001 to FR-003),
    /// retries the held groups the batch can complete (R3), advances
    /// progress (FR-019).
    pub fn apply_remote_changes(&self, changes: RemoteChanges) -> Result<ApplyOutcome>;
}

/// Free function: unchanged signature, default `HoldOptions`.
pub fn apply_remote_changes(
    conn: &mut Connection,
    changes: RemoteChanges,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
) -> Result<ApplyOutcome>;

/// New: the same with explicit options (limits + hold policy).
pub fn apply_remote_changes_with(
    conn: &mut Connection,
    changes: RemoteChanges,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
) -> Result<ApplyOutcome>;

pub struct ApplyOutcome {
    pub report: ApplyReport,
    pub skipped: Vec<SkippedChange>,
    pub groups: GroupOutcome,      // new
}

pub struct GroupOutcome {
    pub held: Vec<GroupRef>,        // newly held, with reason
    pub released: Vec<GroupRef>,    // held before, applied now
    pub discarded: Vec<GroupRef>,   // held before, rows deleted (FR-012)
    pub refused: Vec<Refused>,      // over the limit (FR-018)
}

pub struct GroupRef { pub origin: Uuid, pub hlc: String, pub scope: Option<String>, pub reason: HeldReason }
pub struct Refused  { pub origin: Uuid, pub hlc: String, pub scope: Option<String> }

#[non_exhaustive]
pub enum HeldReason {
    MissingTable(String),
    MissingColumn { table: String, column: String },
    IncompleteRow { table: String },
    Constraint { table: String, kind: ConstraintKind },
    AfterHeld,
    Policy(String),
    Refetch,
}

// ConstraintDecision gains `Hold`; SignatureApplyPolicy returns it.
```

`ApplyReport` gains `held`, `released` and `discarded` counters (changes,
not groups) and loses `skipped_unknown_table` and `skipped_unknown_column`;
`SkipReason` loses `MissingTable` and `UnknownColumn` (R11). SC-004:
`applied + held + discarded + every skipped_* + refused == incoming changes + retried changes`, where
`refused` counts the changes of refused groups. `released` is a subset of
`applied` and is not counted separately.

## Retrying, listing, discarding

```rust
impl Database {
    /// Retry every held group, scope by scope in HLC order (FR-010, FR-011).
    pub fn retry_held(&self) -> Result<GroupOutcome>;

    /// Result of the last automatic retry after a migration (R8).
    pub fn last_retry(&self) -> Option<std::result::Result<GroupOutcome, String>>;

    pub fn held_groups(&self) -> Result<Vec<HeldGroup>>;

    /// Discard the held groups of `scope` (None: unscoped) with HLC <= `up_to`.
    pub fn discard_held(&self, scope: Option<&str>, up_to: &str) -> Result<usize>;
}

pub struct HeldGroup {
    pub origin: Uuid, pub hlc: String, pub scope: Option<String>,
    pub reason: HeldReason, pub bytes: usize, pub tables: Vec<String>,
    pub refetch: bool,
}

// MigrationReport gains `pub retry: Option<Result<GroupOutcome, String>>`.
```

## Progress

```rust
pub type ProgressVector = BTreeMap<Uuid, String>;

impl Database {
    /// Stored progress, unchanged by anything else.
    pub fn progress(&self) -> Result<ProgressVector>;

    /// The vector to request from a peer: progress, lowered to just below
    /// each group marked for a fresh copy. Clears the floors (R5).
    pub fn begin_pull(&self) -> Result<ProgressVector>;

    /// Raise each origin to the peer's served value unless it has a floor;
    /// remove refetch-marked groups the origin passed without returning a
    /// replacement copy (FR-021).
    pub fn finish_pull(&self, served: &ProgressVector) -> Result<()>;
}

/// `hlc` lowered by one time unit; `None` when nothing lies below.
pub fn hlc_just_below(hlc: &str) -> Option<String>;
```

## Import (one-time migration of a consumer's own data, R10)

```rust
impl Database {
    /// Store as held: nothing applied, progress unchanged, no limits; a
    /// group without changes or with two HLCs fails the whole import.
    pub fn import_held(&self, groups: Vec<ImportedGroup>) -> Result<usize>;
    /// Raise only, never lower.
    pub fn import_progress(&self, progress: &ProgressVector) -> Result<()>;
}

pub struct ImportedGroup {
    pub changes: Vec<ColumnChange>,   // one HLC
    pub scope: Option<String>,
    pub reason: HeldReason,
    pub refetch: bool,
}
```
