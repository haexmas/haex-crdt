# Implementation Plan: Held changes

**Branch**: `002-held-changes` | **Date**: 2026-12-08 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/002-held-changes/spec.md`

## Summary

The apply pipeline holds a transaction group it cannot apply yet instead of
skipping it, keeps it in crate-owned bookkeeping, and applies it by itself
when the missing part arrives: with a batch that completes its row, after a
migration, or on request. A pass before any write holds groups for a missing
table or column, a consumer's own reason, an earlier held group of the same
scope, or refuses them over the scope's limit. A constraint failure during
the write rolls the apply back to a savepoint, holds every group of that row
and runs the write again without them. Per-origin progress moves into the
crate and advances in the same transaction, never past a refused group.
Decisions in [research.md](research.md), storage in
[data-model.md](data-model.md), API in [contracts/api.md](contracts/api.md).

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher), uhlc 0.9,
serde/serde_json, uuid. No new dependency; the randomized convergence test
uses a seeded generator written in the test.

**Storage**: the store's own SQLite file; three new crate-owned `_no_sync`
tables from crate migrations `0003` and `0004`

**Testing**: `cargo test` on both feature sets (default, `raw-connection`);
unit tests in separate files beside the modules; integration tests in
`tests/`

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`, published on crates.io)

**Performance Goals**: SC-003, at most 5% more time per apply call when
nothing is held

**Constraints**:
- A group lands whole or not at all (FR-004).
- Remote changes still apply with foreign keys off.
- Source files stay under 500 lines; tests in separate files (constitution).
- No logging dependency: results go through return values.

**Scale/Scope**: held data up to 256 MiB per scope by default; batches up
to `max_transaction_bytes`

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

`.specify/memory/constitution.md` is the unfilled template; the governing
text is the spaex constitution (`.spaex/constitution.md`).

| Rule | Status |
|---|---|
| Work in a repository-local worktree on a topic branch, PR to `main` | Pass: `.worktrees/002-held-changes`, branch `002-held-changes` |
| Conventional Commits; breaking changes with `!` and `BREAKING CHANGE:` | Pass: planned as `feat(apply)!:` etc., R11 lists what breaks |
| No squash merge | Pass: rebase or merge commit |
| Files over 500 lines split | Pass: new code in new modules (Project Structure); `engine.rs` (378) gains the restart only through a new file |
| Tests in separate files | Pass: `tests/` directories beside each module |
| No agent attribution, no secrets, no local absolute paths | Pass |
| Phasing discipline | Pass: haex-vault, the consumer, is in daily use and waits on this |

Re-check after Phase 1: no change; the design adds no violation.

## Reuse

**Reused as it is**

- `group_by_hlc_key`, `src/crdt/apply/grouping.rs:34`: splits a batch into
  transaction groups.
- `group_by_row_key_hlc_ordered`, `src/crdt/apply/grouping.rs:55`: row
  groups in HLC order, unchanged in the write phases.
- `hlc_origin`, `src/crdt/hlc.rs:389`: a group's origin (R1).
- `hlc_order::compare` and the SQL order helpers,
  `src/crdt/hlc_order.rs:54,92,105`: progress, floors, retry order.
- `load_delete_shadow_map`, `delete_shadows_insert`, `canonical_row_key`,
  `src/crdt/apply/delete_propagation.rs`: discard by delete (R4), row keys of
  held rows.
- `ColumnChange` with `Serialize`/`Deserialize`,
  `src/crdt/scanner/mod.rs:64`: storage format of held changes.
- The group-size measure of `paginate_changes`,
  `src/crdt/scanner/mod.rs:402`: drawn out into a shared helper (see
  Extended), so limits and pages measure alike.
- `get_table_schema`, `src/crdt/trigger/mod.rs:197`: missing table and
  column detection.
- `with_fk_disabled`, `src/crdt/cleanup/mod.rs`: unchanged around apply and
  retry.

**Extended**

- `apply_remote_changes` (free function), `src/crdt/apply/engine.rs:80`:
  gains `HoldOptions`, the classification pass, the retried held groups and
  the restart on a constraint hold. Callers: `Database::apply_remote_changes`
  (`src/database/mod.rs:284`), the apply tests under
  `src/crdt/apply/tests/`, `tests/end_to_end.rs`.
- `plan_row_group`, `src/crdt/apply/engine.rs:206`, and
  `classify_eligibility`, `src/crdt/apply/row.rs:189`: no longer record
  `MissingTable` and `UnknownColumn`; the classification pass has held such
  groups before they get here. Callers: `run_phase`
  (`src/crdt/apply/phase.rs:64`).
- `ConstraintDecision`, `src/crdt/apply/policy_types.rs:106`: gains `Hold`.
  `report_refused`, `src/crdt/apply/phase.rs:162`, turns it into a restart
  signal. `SignatureApplyPolicy::on_constraint`,
  `src/crdt/apply/signature_policy.rs:77`, returns `Hold`. The test policies
  in `src/crdt/apply/tests/policy/insert_constraint.rs` keep their own
  answers.
- `ApplyOutcome`, `ApplyReport`, `SkipReason`, `src/crdt/apply/report.rs`:
  gain `groups` and the held, released and discarded counters; lose the
  missing-table and unknown-column skips (R11).
- `CRATE_MIGRATIONS`, `src/db/migrations/bootstrap.rs:34`: gains
  `0003_held_groups` and `0004_origin_progress`; `src/table_names.rs` gains
  the three table names.
- `MigrationReport`, `src/db/migrations/engine.rs:49`: gains `retry`.
- `Database::open` and `Database::apply_migrations`,
  `src/database/mod.rs:119,226`, and `run_write` in schema mode,
  `src/database/write.rs:291`: run the automatic retry after their commit
  (R8).
- `DatabaseConfig`, `src/database/config.rs:70`: gains `hold_limits` and
  `hold_policy`; every construction in tests and docs gains the defaults.
- `hlc_order`, `src/crdt/hlc_order.rs`: gains `just_below` for HLCs of any
  width, exported as `hlc_just_below`.
- `paginate_changes`, `src/crdt/scanner/mod.rs:384`: its group-size
  computation moves into `group_bytes`, which the limits use too.

**New**

- `src/crdt/hold/mod.rs`: `HoldPolicy`, `Hold`, `GroupView`, `NoHoldPolicy`,
  `HoldLimits`, `HoldOptions`, `HeldReason`, `GroupOutcome`, `GroupRef`,
  `Refused`, `HeldGroup`. Candidates looked at: `ApplyPolicy` (per row and
  per call, R6), `SkipReason` (final skips only); neither fits a group-level,
  durable decision.
- `src/crdt/hold/store.rs`: reads and writes the held tables (insert or
  replace a marked group, load by rows, by reason, by scope in HLC order,
  delete, sizes per scope). No existing store for crate data besides the
  HLC config row.
- `src/crdt/hold/classify.rs`: the classification pass (R2 steps 1 to 4).
- `src/crdt/hold/retry.rs`: retry of all held groups, scope by scope (FR-011).
- `src/crdt/apply/attempt.rs`: the savepoint and restart around the write
  phases (R2), taken out of `engine.rs` to keep it below the limit.
- `src/crdt/progress.rs`: progress, floors, `begin_pull`, `finish_pull`,
  import. Candidate looked at: `HlcService::persist_remote_timestamp`, one
  value for the local clock, not per origin; kept apart.
- `src/database/held.rs`: the `Database` methods of the contract
  (`retry_held`, `last_retry`, `held_groups`, `discard_held`, `progress`,
  `begin_pull`, `finish_pull`, `import_held`, `import_progress`), so
  `src/database/mod.rs` (365) stays small.
- `src/db/migrations/sql/0003_held_groups.sql`,
  `src/db/migrations/sql/0004_origin_progress.sql`.

## Project Structure

### Documentation (this feature)

```text
specs/002-held-changes/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/api.md
├── checklists/requirements.md
└── tasks.md            # /speckit-tasks
```

### Source Code (repository root)

```text
src/
├── crdt/
│   ├── apply/
│   │   ├── engine.rs           # extended: HoldOptions, pass, retried groups
│   │   ├── attempt.rs          # new: savepoint + restart
│   │   ├── phase.rs            # extended: ConstraintDecision::Hold
│   │   ├── policy_types.rs     # extended
│   │   ├── report.rs           # extended
│   │   ├── row.rs              # extended
│   │   ├── signature_policy.rs # extended
│   │   └── tests/              # existing tests updated, held_*.rs new
│   ├── hold/
│   │   ├── mod.rs
│   │   ├── classify.rs
│   │   ├── store.rs
│   │   ├── retry.rs
│   │   └── tests/
│   ├── progress.rs
│   ├── progress/tests.rs
│   ├── hlc_order.rs            # extended: just_below
│   └── scanner/mod.rs          # extended: group_bytes
├── database/
│   ├── config.rs               # extended
│   ├── held.rs                 # new
│   ├── mod.rs, write.rs        # extended: automatic retry
│   └── tests/held_*.rs, progress.rs
├── db/migrations/
│   ├── bootstrap.rs, engine.rs # extended
│   └── sql/0003_held_groups.sql, 0004_origin_progress.sql
└── table_names.rs              # extended
tests/
└── held_changes_convergence.rs # SC-001, randomized, seeded
```

**Structure Decision**: one library crate as today; the feature gets its own
module `crdt::hold` beside `crdt::apply`, because holding spans apply,
migrations and the `Database` facade.

## Delivery order

1. Shared pieces: `group_bytes`, `just_below`, the migrations and table
   names, `HoldLimits`/`HoldPolicy` in the config (all Extended entries the
   rest depends on).
2. User Story 1 and 2 together (both P1, progress depends on what is held):
   store, classification, restart, retry on apply and after migrations,
   progress with floors.
3. User Story 3: hold policy, scopes, `AfterHeld`, discard, listing.
4. User Story 4: limits and refusal.
5. User Story 5: refetch marks, `begin_pull`/`finish_pull` lowering.
6. Import, README, CHANGELOG migration notes, the convergence test and the
   cost check (SC-001, SC-003).

## Complexity Tracking

No constitution violation to justify.
