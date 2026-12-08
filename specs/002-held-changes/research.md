# Research: Held changes

Decisions behind [plan.md](plan.md). Each names what was chosen, why, and
what was set aside.

## R1. A group's origin is the node of its HLC

**Decision**: The origin of a transaction group is `hlc_origin(hlc)`
(`src/crdt/hlc.rs:389`), the device UUID uhlc built the node id from. A
group whose HLC has no origin is refused by the preflight as malformed.

**Rationale**: All changes of one HLC share it by construction, haex-vault
keys its progress by exactly this value (`sync/progress.rs:34` there), and
it needs no trust in the per-change `device_id` field.

**Alternatives**: `ColumnChange::device_id`: a second source of the same
fact that could disagree with the HLC; rejected.

## R2. Classify whole groups before writing; restart on a constraint

**Decision**: The engine gains a classification pass over transaction
groups before any write. It holds a group when

1. the consumer's hold policy holds it (R6); asked first, so it can answer
   `Refetch` for a group a missing column would hold;
2. a table it writes does not exist (`MissingTable`), or lacks a column it
   writes (`MissingColumn`); a delete-log entry is checked against its
   target table and its own columns;
3. its scope has a held group with a lower HLC, held before this call and
   not retried by it, or held earlier in this call (`AfterHeld`). A call
   that retries a held group retries its whole scope, so a released group
   lets the groups behind it through in HLC order;
4. it would exceed its scope's limit: then it is refused, not held (R7).

The remaining groups are applied as today, inside one savepoint. When a
row's write still fails a constraint after the phase-end retries and the
policy answers `ConstraintDecision::Hold`, the engine rolls back to that
savepoint, holds every group that has a cell in that row (several groups
build one row, see the spec's Context), and runs the write phases again
without them. Each restart removes at least one group, so the loop ends.

A `NOT NULL` failure on an INSERT is reported as `IncompleteRow`; the
other kinds keep their constraint kind as reason.

**Rationale**: Holding must be per group (FR-004), but today's skips happen
per row in the middle of the write loop, after other rows of the same group
have landed. Schema gaps are visible beforehand; constraint failures only
when SQLite runs the write. Rolling back and restarting is the only way to
undo the other rows of a group without building a second write path, and it
costs nothing when no constraint fails.

**Alternatives**:
- A savepoint per transaction group: the engine writes per row, and a row
  merges cells of several groups, so a group is not a contiguous unit of
  writes. Rejected.
- Predicting `NOT NULL` from the schema (haex-vault's `required_columns`):
  needs `ColumnInfo` to carry `notnull` and the default, and still cannot
  predict `UNIQUE` or `CHECK`. The constraint path covers all four with
  one mechanism; rejected.

## R3. Which held groups an apply call retries

**Decision**: Before classifying, an apply call loads and adds to its batch:

- held groups that write a row the batch writes (index on table and row
  key), which completes incomplete rows (FR-008);
- held groups whose reason is a constraint other than `NOT NULL` on INSERT,
  because a change to any other row can release a `UNIQUE` value.

After a migration, a schema-mode write, or on `retry_held`, every held
group is retried, scope by scope in HLC order (FR-009 to FR-011).

**Rationale**: Retrying everything on every apply would make a large hold
(up to the limit, 256 MiB) a cost of every call; SC-003 bounds the cost of
the common case. The two sets above are exactly what a batch without
schema changes can complete.

**Alternatives**: Retry everything on every apply: rejected for cost.
Retry only on explicit calls: misses User Story 1's "without a further
call".

## R4. Discarding by delete

**Decision**: When a held group is retried, its row changes go through the
engine's existing delete-shadow check (`load_delete_shadow_map`,
`delete_shadows_insert`, `src/crdt/apply/delete_propagation.rs:51,71`). If
every row it writes is absent locally and shadowed by a delete at the same
or a newer HLC, the group is discarded and reported (FR-012). A group with
some rows shadowed is applied; the shadowed rows count as
`ShadowedByDelete`, a final skip.

**Rationale**: A local delete and a remote delete both land in the delete
log, so one check covers both, with the rule the engine already applies to
inserts.

## R5. Progress and the pull boundary

**Decision**: Progress per origin lives in
`haex_crdt_origin_progress_no_sync`. An apply call raises each origin to
the newest HLC among its groups that were applied, held or finally skipped,
but never to or past a refused group of that origin.

A refused group sets a **floor** for its origin: no later call may advance
the origin past it. `Database::begin_pull` returns the vector to request
(stored progress, lowered to just below every group marked for a fresh
copy) and clears the floors, because a pull that starts there sends the
refused groups again. `Database::finish_pull(served)` raises each origin to
the peer's served value unless it has a floor, and removes the marks of
groups the origin has now passed (FR-021).

**Rationale**: haex-vault blocks an origin for the rest of one pull and
starts the next pull from stored progress; the floor keeps that rule across
the several apply calls of one pull without the crate knowing about pages
or transport. `finish_pull` carries haex-vault's end-of-pull advance to the
served vector (origins whose changes were all overwritten send none).

**Alternatives**:
- Floors cleared when the refused group arrives again: a group overwritten
  on the sender never arrives again, so the origin would block forever.
- No floor, only per-call refusal: page 2 of a pull would advance past a
  group refused on page 1. Both rejected.

## R6. The consumer's own holds: a `HoldPolicy` in the configuration

**Decision**: A new trait `HoldPolicy`, set in `DatabaseConfig` (default:
holds nothing), with

- `scope(table) -> Option<String>`: the scope of a table;
- `hold(conn, group) -> Option<Hold>`, where `Hold` is a reason string, or
  `Refetch` to mark the group for a fresh copy.

It is asked when a group is classified, on every apply and every retry,
also the automatic retry after a migration.

**Rationale**: The automatic retry after a migration runs without a
consumer call, so a hold policy passed per call would be skipped there and
the crate would apply groups the consumer wants held. Keeping it apart from
`ApplyPolicy` keeps that trait's per-row contract unchanged.

**Alternatives**: A `RowDecision::Hold` in `ApplyPolicy`: per row, while
holding is per group; and `ApplyPolicy` is passed per call. Rejected.

## R7. Limits

**Decision**: `DatabaseConfig::hold_limits` with a per-scope limit and one
for unscoped groups, both 256 MiB by default. Size is the serialized size of
the group's changes, the measure `paginate_changes` uses
(`src/crdt/scanner/mod.rs:402`). A group that would cross its scope's limit
is refused; every later group of the same origin in the call is refused too
(FR-017), and the origin gets a floor (R5). A group already held does not
count twice.

## R8. Failures of the automatic retry

**Decision**: The automatic retry after a migration runs in its own
transaction after the migration committed. Every automatic retry keeps
its result or error for `Database::last_retry()`; `apply_migrations` also
returns it in a new field `MigrationReport::retry`. `Database::open` returns
the store and a schema-mode write the caller's own result type, so for them
`last_retry()` is the only way to read it. A failed retry leaves the groups
held.

**Rationale**: The crate has no logging dependency; a migration must not
fail because data could not be applied (FR-009).

## R9. Storage format

**Decision**: Two crate-owned tables from a new crate migration
`0003_held_groups.sql` (see [data-model.md](data-model.md)): one row per
held group with the changes as JSON (`ColumnChange` is already
`Serialize`/`Deserialize`), and one row per (group, table, row key) for the
lookups in R3 and R4. Progress gets `0004_origin_progress.sql`.

**Rationale**: Crate migrations are the existing path for crate-owned
bookkeeping (`src/db/migrations/bootstrap.rs:34`); `_no_sync` keeps the
tables out of sync.

## R10. Import from haex-vault

**Decision**: `Database::import_held(groups)` and
`Database::import_progress(vector)` take groups and a vector as the
consumer has them, and store them as if they had been held or applied,
without applying. haex-vault calls them once in a migration of its own and
then drops its tables.

## R11. Breaking changes

`ApplyReport::skipped_unknown_table` and `skipped_unknown_column`,
`SkipReason::MissingTable` and `UnknownColumn` go: those changes are held
now. `ConstraintDecision` gains `Hold`, which `SignatureApplyPolicy`
returns. The free function `apply_remote_changes` keeps its signature with
default hold options; `apply_remote_changes_with` takes them explicitly.
`DatabaseConfig` gains two fields. The release is `0.6.0`.
