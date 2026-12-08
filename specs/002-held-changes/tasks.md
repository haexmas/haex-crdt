---

description: "Task list for held changes"
---

# Tasks: Held changes

**Input**: Design documents from `specs/002-held-changes/`

**Prerequisites**: [plan.md](plan.md), [spec.md](spec.md), [research.md](research.md), [data-model.md](data-model.md), [contracts/api.md](contracts/api.md), [quickstart.md](quickstart.md)

**Tests**: requested. Every acceptance scenario of the spec is a test, written
before the code it checks and seen failing first. Tests live in separate
files (constitution); every new source file stays below 500 lines.

**Organization**: the Extended entries of the plan's Reuse section, with their
callers, come first (Phase 2). User Stories 1 and 2 are one phase because
progress depends on what is held (plan, Delivery order).

**Every task** ends with `cargo build --all-targets` passing on both feature
sets; a story's phase ends with its tests and the whole suite green.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an open task)
- **[Story]**: US1 to US5 as in spec.md

---

## Phase 1: Setup

- [X] T001 Measure the 0.5 baseline for SC-003 before any code changes: add `tests/apply_cost.rs` (an `#[ignore]` test, `raw-connection`) that opens a store with one synced table, applies 200 batches of 50 transaction groups each that all apply, and prints the median time per `apply_remote_changes` call over 5 runs; run it in release mode on this branch's base and write the figure, the machine and the command into `specs/002-held-changes/cost.md`.

---

## Phase 2: Foundational (blocking)

**Purpose**: the Extended entries every story builds on. No behaviour change
yet beyond the new tables existing.

- [X] T002 [P] Draw the group-size measure out of `paginate_changes` in `src/crdt/scanner/mod.rs` (line ~402) into `pub(crate) fn group_bytes<T: Serialize>(group: &[T]) -> usize` in the same file and make `paginate_changes` call it; existing scanner tests stay green unchanged.
- [X] T003 [P] Add `pub fn just_below(hlc: &str) -> Option<String>` to `src/crdt/hlc_order.rs`: decrement the time part as a decimal digit string of any width (no integer parse), keep the node part, `None` for time `0`, a malformed time or a missing `/`; export it as `hlc_just_below` from `src/lib.rs`. Tests in `src/crdt/hlc_order/tests.rs`: `10/ab` → `9/ab`, `100/ab` → `99/ab`, a 30-digit time, `0/ab` → `None`, `x/ab` → `None`, and `compare(just_below(h), h) == Less`.
- [X] T004 [P] Add the table-name constants `TABLE_HELD_GROUPS = "haex_crdt_held_groups_no_sync"`, `TABLE_HELD_ROWS = "haex_crdt_held_rows_no_sync"`, `TABLE_ORIGIN_PROGRESS = "haex_crdt_origin_progress_no_sync"` to `src/table_names.rs` and export them; write `src/db/migrations/sql/0003_held_groups.sql` and `src/db/migrations/sql/0004_origin_progress.sql` exactly per [data-model.md](data-model.md) (columns, `UNIQUE (origin, hlc)`, index `(scope, hlc)`, held-rows primary key `(group_id, table_name, row_pks)` and index `(table_name, row_pks)`, progress `origin` primary key with nullable `hlc` and `floor`); append both to `CRATE_MIGRATIONS` in `src/db/migrations/bootstrap.rs`. Test in `src/db/migrations/tests/held_tables.rs` (registered in `src/db/migrations/tests.rs`): a fresh store and a store created with the 0.5 migrations both have the three tables after open, and they are not synced (no triggers, `_no_sync`).
- [X] T005 [P] Create `src/crdt/hold/mod.rs` with the types of [contracts/api.md](contracts/api.md): `HoldPolicy` (`scope`, `hold`, both defaulted), `Hold`, `GroupView`, `NoHoldPolicy`, `HoldLimits` (`Default`: 256 MiB each), `HoldOptions<'a> { limits: HoldLimits, policy: &'a dyn HoldPolicy }` with `Default`, `HeldReason` (`#[non_exhaustive]`, with `as_str`/`parse` for the `reason`+`detail` columns of data-model.md), `GroupOutcome`, `GroupRef`, `Refused`, `HeldGroup`; declare `pub mod hold;` in `src/crdt/mod.rs` and export the types from `src/lib.rs`. Round-trip test of `HeldReason` storage form in `src/crdt/hold/tests/reason.rs`.
- [X] T006 Add `hold_limits: HoldLimits` and `hold_policy: Arc<dyn HoldPolicy>` to `DatabaseConfig` in `src/database/config.rs` with defaults `HoldLimits::default()` and `Arc::new(NoHoldPolicy)`; update every construction of `DatabaseConfig` in `src/`, `tests/` and doc comments (depends on T005).
- [X] T007 Extend `src/crdt/apply/report.rs`: `ApplyOutcome::groups: GroupOutcome`; `ApplyReport` gains `held`, `released`, `discarded` and `refused`, counted in changes, all zero until US1. The removal of `skipped_unknown_table`, `skipped_unknown_column`, `SkipReason::MissingTable` and `SkipReason::UnknownColumn` happens in T020, where their code paths go (depends on T005).
- [X] T008 Add `ConstraintDecision::Hold` in `src/crdt/apply/policy_types.rs`; make `SignatureApplyPolicy::on_constraint` (`src/crdt/apply/signature_policy.rs:77`) return it; in `report_refused` (`src/crdt/apply/phase.rs:162`) treat `Hold` like `SkipRow` for now (US1 turns it into the restart). Update the doc of `on_constraint` in `src/crdt/apply/policy.rs`. The test policies in `src/crdt/apply/tests/policy/insert_constraint.rs` keep their answers.
- [X] T009 Add `apply_remote_changes_with(…, options: HoldOptions<'_>)` beside the free function `apply_remote_changes` in `src/crdt/apply/engine.rs`, which keeps its signature and passes `HoldOptions::default()` (changed in implementation: no caller has to change), options unused yet; `Database::apply_remote_changes` (`src/database/mod.rs:284`) passes its config's limits and policy; every other caller (`src/crdt/apply/tests/**`, `tests/end_to_end.rs`, doc examples) passes `HoldOptions::default()` (depends on T005, T006).

**Checkpoint**: everything builds and the whole suite passes unchanged.

---

## Phase 3: User Stories 1 and 2 - nothing lost, progress never past it (P1) 🎯 MVP

**Goal**: groups that cannot apply are held durably and applied when they can;
per-origin progress advances with them and never past what was not kept.

**Independent test**: the US1 and US2 tests below pass, and the existing
tests with their expectations changed in T024.

### Tests (write first, see them fail)

- [X] T010 [P] [US1] `src/crdt/hold/tests/store.rs`: store a group, load it by a row it writes, by reason, by scope in HLC order; storing the same `(origin, hlc)` twice keeps one; deleting a group deletes its held-rows entries; sizes per scope sum `bytes`.
- [X] T011 [P] [US1] `src/database/tests/held_incomplete.rs`: a row inserted by HLC1 with `title NOT NULL` overwritten by HLC3; apply the HLC1 group alone → held as `IncompleteRow`, outcome names it, other groups of the batch apply; apply HLC3 → released, row equals the sender's, nothing held (US1-1, US1-2). Both groups in one batch → applied, nothing held. A group writing two rows, one incomplete → neither row written (FR-004).
- [X] T012 [P] [US1] `src/database/tests/held_schema.rs`: a group for a missing table and one for a missing column are held as `MissingTable`/`MissingColumn`; `apply_migrations` with the migration that creates them releases both, and `MigrationReport::retry` and `last_retry()` report it (US1-3, FR-009); a delete-log entry for a missing table is held and deletes the row once table and row exist; a schema-mode write that adds the column releases the group too.
- [X] T013 [P] [US1] `src/database/tests/held_constraint.rs`: a `UNIQUE` value still held by another row → group held as `Constraint(Unique)`, released by the later apply that frees the value (US1-4); a `CHECK` failure held and released after a migration relaxes the check; the other rows of a held group are not written; a group of another origin in the same batch still applies.
- [X] T014 [P] [US1] `src/database/tests/held_lifecycle.rs`: a held group survives reopen and is released by the next fitting apply (US1-5); a held group whose row is deleted locally is listed under `discarded` by `retry_held()` (US1-6, FR-012); an insert shadowed by the delete log is still skipped as `ShadowedByDelete`, not held (US1-7, FR-007); a group already held arriving again is not held twice and not applied twice (US2-5, FR-006).
- [X] T015 [P] [US2] `src/database/tests/progress.rs`: a fully applied batch raises each origin to its newest HLC (US2-1); a held group counts (US2-2); a batch failing as a whole changes no progress (US2-4, FR-020); progress never decreases when an older batch arrives; `finish_pull(served)` raises origins without changes to the served value; `progress()` reads what was stored.
- [X] T016 [P] [US1] Add `assert_accounted(&outcome, changes_in)` in `src/database/tests/held_support.rs` (registered in `src/database/tests/mod.rs`) checking SC-004: the changes passed in plus the changes of held groups the call retried equal `applied + held + discarded + refused + every skipped_*`, where `held` counts the changes of groups still held after the call. Call it in every test of T011 to T015.

### Implementation

- [X] T017 [US1] Implement `src/crdt/hold/store.rs` per data-model.md: insert (or replace when `refetch = 1`), held-rows entries via `canonical_row_key`, load by rows, by reasons, by scope in HLC order (`hlc_order` SQL helpers), delete with held rows, bytes per scope (T010 green).
- [X] T018 [US1] Implement `src/crdt/hold/classify.rs` step 1 of R2: per transaction group (`group_by_hlc_key`), `MissingTable` when `get_table_schema` is empty, `MissingColumn` for a column not in the schema; a delete-log entry checked against its target table. Returns the groups to write and the groups to hold with reasons.
- [X] T019 [US1] Implement `src/crdt/apply/attempt.rs`: run the three write phases inside a savepoint; when `report_refused` (`src/crdt/apply/phase.rs:162`) gets `ConstraintDecision::Hold`, end the attempt with the row's group HLCs, roll back to the savepoint, hold those groups (`IncompleteRow` for `NOT NULL` on INSERT, else `Constraint { kind }`) and run again without them; loop until an attempt completes. Move the phase sequence out of `engine.rs` into it.
- [X] T020 [US1] Wire `src/crdt/apply/engine.rs`: load held groups per R3 (rows the batch writes; constraint reasons other than `IncompleteRow`), merge them into the batch, classify (T018), discard by delete per R4, run `attempt` (T019), store new holds, delete released groups, fill `ApplyOutcome::groups` and the counters; drop the `MissingTable`/`UnknownColumn` paths from `plan_row_group` and `classify_eligibility` (`src/crdt/apply/row.rs:189`). Keep `engine.rs` under 500 lines.
- [X] T021 [US1] Implement `src/crdt/hold/retry.rs`: retry every held group, scope by scope in HLC order, through the same classify/attempt path, stopping a scope at its first group that still cannot apply (FR-011); returns `GroupOutcome`.
- [X] T022 [US2] Implement `src/crdt/progress.rs` (tests in `src/crdt/progress/tests.rs`): `advance(tx, per_origin)` raising only, called from `engine.rs` in the apply transaction with the newest HLC per origin of groups applied, held or finally skipped (FR-019); `read`; `begin_pull` (clears floors, no lowering yet), `finish_pull` (raise to served unless floored).
- [X] T023 [US1] Add `src/database/held.rs` with `retry_held`, `last_retry`, `held_groups`, `progress`, `begin_pull`, `finish_pull`; run the automatic retry after the commit in `Database::open` and `Database::apply_migrations` (`src/database/mod.rs:119,226`) and after a schema-mode commit in `run_write` (`src/database/write.rs:291`), storing its result for `last_retry()`; add `MigrationReport::retry` (`src/db/migrations/engine.rs:49`). A failing retry never fails the migration.
- [X] T024 [US1] Change the expectations of the existing tests that relied on the removed skips or on `SkipRow` from skips to holds (`src/crdt/apply/tests/**`, `src/database/tests/**`, `tests/end_to_end.rs`); the constraint tests in `src/crdt/apply/tests/policy/insert_constraint.rs` that use `SignatureApplyPolicy` now expect `Hold`.

**Checkpoint**: US1 and US2 tests and the whole suite green on both feature sets.

---

## Phase 4: User Story 3 - the consumer decides what else waits (P2)

**Goal**: a `HoldPolicy` holds groups with its own reason and scope; later
groups of the scope wait; the consumer discards and lists.

**Independent test**: T025.

- [X] T025 [P] [US3] `src/database/tests/held_policy.rs`: a policy holding every group of one table while a flag is set → those groups held as `Policy(reason)`, later groups of its scope held as `AfterHeld`, other tables apply (US3-1); clearing the flag and `retry_held()` applies the scope in HLC order and stops at the first still blocked (US3-2); `discard_held(scope, up_to)` removes exactly those (US3-3); `retry_held()` reports applied, discarded and still held (US3-4); the policy is asked during the automatic retry after a migration (R6); `held_groups()` lists scope, origin, HLC, reason, bytes, tables.
- [X] T026 [US3] Extend `src/crdt/hold/classify.rs` with R2 steps 2 and 3: `HoldPolicy::scope` per group (the first table's scope; a group spanning scopes takes the lowest scope name and reports it), `HoldPolicy::hold` with a read-only view, `AfterHeld` when the store holds groups of that scope; add `discard_held` to `src/crdt/hold/store.rs` and `src/database/held.rs`.

---

## Phase 5: User Story 4 - held changes stay within limits (P2)

**Goal**: a full scope refuses groups without dropping anything; progress waits.

**Independent test**: T027.

- [X] T027 [P] [US4] `src/database/tests/held_limits.rs` with a small `HoldLimits`: a group over the limit is refused, neither held nor applied, outcome names the full scope (US4-1, FR-018); later groups of that origin in the call are refused too (US4-2); an already held group arriving again does not count twice (US4-3); two origins, one refused → the other's progress covers its batch, the refused origin stops below the group (US2-3); a second apply in the same pull does not pass the floor; `begin_pull` clears it and the resent group is held once space is free.
- [X] T028 [US4] Implement R2 step 4 and R7 in `src/crdt/hold/classify.rs` (size with `group_bytes`, sum per scope from the store, refusal and same-origin refusal) and floors in `src/crdt/progress.rs` (set at the lowest refused HLC, respected by `advance` and `finish_pull`).

---

## Phase 6: User Story 5 - a change that can never apply is fetched again (P3)

**Goal**: a group the policy marks `Refetch` is requested again and replaced.

**Independent test**: T029.

- [X] T029 [P] [US5] `src/database/tests/held_refetch.rs`: hold a group for a column, rename the column locally, a policy answers `Hold::Refetch` → `begin_pull()` returns just below the group for its origin, `progress()` unchanged (US5-1); applying the fresh copy with the new name releases it and the value lands; `finish_pull` past the group without a copy removes it (US5-2); `finish_pull` not reaching it keeps the mark (US5-3); a fresh copy held again replaces the marked row.
- [X] T030 [US5] Implement the mark in `src/crdt/hold/classify.rs` and `src/crdt/hold/store.rs` (`refetch = 1`, replace on fresh copy), the lowering in `begin_pull` with `just_below` and the mark removal in `finish_pull` (`src/crdt/progress.rs`).

---

## Phase 7: Polish and cross-cutting

- [X] T031 [P] `import_held` and `import_progress` in `src/database/held.rs` (R10) with tests in `src/database/tests/held_import.rs`: imported groups are listed, retried and released like held ones; imported progress is raised only, never lowered.
- [X] T032 [P] `tests/held_changes_convergence.rs` (SC-001, `raw-connection`): a seeded xorshift generator builds a random history on store B (inserts, updates overwriting cells, deletes, a migration adding a `NOT NULL DEFAULT` column and one adding a table at random points), scans it, and delivers its transaction groups to store A in random order and random batch cuts, with A running B's migrations at random points; after delivering everything and a final `retry_held()`, A's synced tables equal B's and nothing is held. 1,000 seeds; a failing seed is printed.
- [ ] T033 Re-run `tests/apply_cost.rs` (T001) in release mode and add the figure to `specs/002-held-changes/cost.md`; at most 5% over the baseline (SC-003), otherwise profile and fix before continuing.
- [X] T034 [P] README: in Scope, a paragraph on held changes and per-origin progress (`begin_pull`/`finish_pull`), the transport still out; a section "Upgrading to 0.6" listing what a consumer removes (its own hold, park, replay and progress code), the renamed and removed report fields, `ConstraintDecision::Hold`, the new `apply_remote_changes` parameter and `DatabaseConfig` fields, and the import calls (FR-024). Update the docs of `apply_remote_changes`, `ApplyPolicy`, `ApplyReport` that mention skipping unknown tables or columns.
- [ ] T035 Check: `cargo fmt --all --check`, `cargo clippy --all-targets` with `--features raw-connection` and `--no-default-features` (`-D warnings`), `cargo test --all-targets` on both, `cargo test --doc`, `python3 .code-checks/check.py`, and no source file over 500 lines.
- [ ] T036 Commits: the breaking commits carry `!` and a `BREAKING CHANGE:` footer with the migration steps of T034, so release-plz writes them into CHANGELOG.md and raises the version to 0.6.0; mark the tasks done here; open the PR.

---

## Dependencies & execution order

- Phase 2 before everything; T006 and T007 after T005; T009 after T006.
- Phase 3: tests T010 to T016 first (parallel); T017 → T018 → T019 → T020 → T021; T022 after T020; T023 after T021 and T022; T024 last.
- Phases 4, 5, 6 each after Phase 3; 4 before 6 (refetch is a policy answer); 5 is independent of 4 and 6.
- Phase 7 after the stories it documents or measures; T033 after all code.

## Parallel examples

- Phase 2: T002, T003, T004, T005 together.
- Phase 3 tests: T010 to T015 together, T016 after them.
- After Phase 3: T025 and T027 together.

## Implementation strategy

MVP is Phase 3: with it no remote change is lost and progress is safe, which
fixes the data loss in haex-vault. Phases 4 to 6 add what haex-vault needs to
drop its own code (scopes, limits, refetch); Phase 7 the import and the
evidence (SC-001, SC-003). One PR for the whole feature, one release 0.6.0.
