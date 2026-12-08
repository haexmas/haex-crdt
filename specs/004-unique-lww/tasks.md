---

description: "Task list for concurrent UNIQUE claims converging by LWW"
---

# Tasks: Concurrent UNIQUE claims converge by LWW

**Input**: Design documents from `specs/004-unique-lww/`

**Prerequisites**: [plan.md](plan.md), [spec.md](spec.md), [research.md](research.md), [data-model.md](data-model.md), [contracts/api.md](contracts/api.md), [quickstart.md](quickstart.md)

**Tests**: requested (spec Independent Tests, SC-001 to SC-003). The prototype
commit 75f347c already holds the code and four tests; this list adopts it,
brings it onto `restamp_row` as of eb2ee7e, closes the gaps the plan found
and adds what is missing. A new test is seen failing before the code that
makes it pass. Tests live in separate files; every source file stays below
500 lines.

**Organization**: the plan's Extended entries come first (Phase 2). User
Stories 1 and 2 are one phase: the move case is the guard on the rule
(plan, Delivery order).

**Every task** ends with `cargo build --all-targets` passing on both feature
sets (default, `raw-connection`); a phase ends with the whole suite green.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an open task)
- **[Story]**: US1 to US3 as in spec.md

---

## Phase 1: Setup

- [X] T001 Bring the prototype onto the current `restamp_row` in `src/crdt/apply/unique.rs`: drop the `policy` parameter and the `row_pks_json` field from the call in `clear_and_stamp` and from `Target`, drop `policy` from `stamp_cleared`, and adjust its call in `resolve_unique` in `src/crdt/apply/phase.rs`; `cargo test --features raw-connection unique_conflict` passes again.

---

## Phase 2: Foundational (blocking)

**Purpose**: the Extended entries of the plan's Reuse section, with their callers.

- [X] T002 [P] Extract `pub(super) fn parse_column_hlcs(raw: Option<&str>, table_name: &str) -> Result<serde_json::Map<String, JsonValue>>` from `fetch_existing_hlcs` in `src/crdt/apply/row.rs`: `None` (SQL `NULL`) gives an empty map, a corrupt map is `DatabaseError::SerializationError` with context "`haex_column_hlcs_no_sync` of a row in '<table>'"; `fetch_existing_hlcs` calls it, behaviour unchanged.
- [X] T003 [P] Add `pub unique_cleared: usize` to `ApplyReport` in `src/crdt/apply/report.rs` after `refused`, documented as in contracts/api.md ("Cells this call set to `NULL` to end a collision on a `UNIQUE` index, because the store already held the newer claim on the value. Each clear is stamped as a local write: the next scan ships it."); fix every struct literal of `ApplyReport` in `src/` and `tests/` that lacks `..Default::default()`.
- [X] T004 Replace the inline map parsing in `holder_of` in `src/crdt/apply/unique.rs` with `parse_column_hlcs` (depends on T002).

**Checkpoint**: both feature sets build; the suite is green; no behaviour change.

---

## Phase 3: User Stories 1 and 2 - claims converge, a moved value is not lost (P1) 🎯 MVP

**Goal**: a true collision ends with the newer claim on every store and nothing held (US1); an out-of-order move writes no clear (US2).

**Independent test**: `cargo test --features raw-connection unique_conflict`.

### Tests (write first, see them fail)

- [X] T005 [P] [US1] In `src/database/tests/unique_conflict.rs`, extend `concurrent_claims_of_one_unique_value_converge_on_the_newer_claim` to assert `unique_cleared == 1` in the apply outcome of the store holding the newer claim and `0` on the other (FR-006).
- [X] T006 [P] [US1] Add a test in `src/database/tests/unique_index_shapes.rs` with a table of two nullable `UNIQUE` columns (`slug TEXT UNIQUE, code TEXT UNIQUE`) where the older write collides on both: the store holding the newer claims clears both columns, `unique_cleared == 2`, both stores converge, nothing held (US1-5).
- [X] T007 [P] [US1] Add a test in `src/database/tests/unique_index_shapes.rs` with a composite index `UNIQUE (a, b)`, both nullable, where the incoming group writes only `a` and the stored `b` carries the newer HLC of the incoming row; every store, whichever claim it held first, ends with the same rows (FR-007, research R2 change to the prototype).
- [X] T008 [P] [US1] Add a test in `src/database/tests/unique_conflict.rs` that receives the older claim again after the clear: the row is unchanged and `unique_cleared == 0` (edge case "Replay").
- [X] T009 [P] [US2] Add `a_value_moved_between_rows_arrives_without_a_clear` in `src/database/tests/unique_conflict.rs`: store B holds `x.email = mail`, writes `x.email = old` in one transaction and `y.email = mail` in a second; store A receives the second group, then the first, in separate applies. A ends with `x.email = old`, `y.email = mail`, `unique_cleared == 0` in both outcomes, nothing held (SC-002); a variant delivering both groups in one batch gives the same rows.

### Implementation

- [X] T010 [US1] In `incoming_claim` in `src/crdt/apply/unique.rs`, for an index column the group does not write and a row that exists, add the stored cell's shipped HLC (`shipped_hlc` over the row's map from `parse_column_hlcs`) to the claim's HLCs, so the claim HLC is "newest of the HLCs of those cells: the staged change's HLC, else the stored cell's shipped HLC" (data-model.md); makes T007 pass.
- [X] T011 [US1] Count the clear: have `stamp_cleared` in `src/crdt/apply/unique.rs` return the number of cleared columns and add it to `outcome.report.unique_cleared` in `resolve_unique` in `src/crdt/apply/phase.rs`, only after the write landed; make sure a group that is later rolled back and held (spec 002 restart without the group) does not keep the count from the rolled-back attempt; makes T005, T006, T008 pass.
- [X] T012 [US2] Run T009; if it fails, fix the rule in `src/crdt/apply/unique.rs` so the store holding the older claim never clears ("If the incoming claim is the newer one, the store MUST NOT write a clear", FR-004).

**Checkpoint**: `unique_conflict` and every `held_*` test green on both feature sets.

---

## Phase 4: User Story 3 - a collision that cannot be cleared stays visible (P2)

**Goal**: `NOT NULL`, partial and expression `UNIQUE` indexes behave as in spec 002.

**Independent test**: run `cargo test --features raw-connection unique_conflict`
and `cargo test --features raw-connection held` separately.

- [X] T013 [P] [US3] Add tests in `src/database/tests/unique_index_shapes.rs` for a partial index (`CREATE UNIQUE INDEX … WHERE slug IS NOT NULL AND n > 0`) and an expression index (`CREATE UNIQUE INDEX … ON notes(lower(slug))`): a two-store collision leaves each store with its own claim, one held group whose reason is `Constraint(Unique)`, and `unique_cleared == 0` (US3-2, FR-005).
- [X] T014 [US3] Confirm `a_collision_on_a_not_null_unique_column_stays_held` asserts `unique_cleared == 0` and the held reason; run every existing held-constraint test unchanged (SC-003).

**Checkpoint**: whole suite green on both feature sets.

---

## Phase 5: Polish and cross-cutting

- [X] T015 Run the sync model with the slug column: `PROPTEST_CASES=1000 cargo test --release --features test-support --test sync_model` (target dir outside `/tmp`); all four properties pass (SC-001). Keep any new regression seed in `tests/proptest-regressions/main.txt`.
- [X] T016 [P] FR-008 in `README.md`: a short section on `UNIQUE` collisions: the newer claim keeps the value, the store holding it clears the older claim to `NULL` as its own write, `NOT NULL`/partial/expression indexes stay held, an apply can leave a clear to push (`unique_cleared`).
- [X] T017 [P] FR-008 in the docs of `ApplyPolicy::on_constraint` in `src/crdt/apply/policy.rs` and the module doc of `src/crdt/apply/signature_policy.rs`: which `UNIQUE` refusals still reach the hook after LWW resolution.
- [X] T018 Run the quickstart checks: `cargo fmt --all --check`, clippy `--lib --tests` with `-D warnings` on both feature sets, `cargo test` on both, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`, `python3 .code-checks/check.py` and `--commits origin/main..HEAD`; remove `.code-checks/__pycache__` afterwards; `wc -l` of `unique.rs`, `phase.rs`, `report.rs` below 500.

---

## Phase 6: Signed clear after spec 003

**Purpose**: spec 003 landed on `main` first (#88). It removed
`restamp_row`, signs every local write before `COMMIT` and makes every peer
refuse an unsigned change, so the unsigned clear of T001 to T018 would never
converge. Rebase onto it and sign the clear (FR-003 as revised, research
R5).

- [X] T019 Rebase `004-unique-lww` onto `origin/main`, dropping the sync-model test commit #86 merged; resolve `src/crdt/apply/report.rs` (keep `refused_signature` and `unique_cleared`) and `tests/proptest-regressions/main.txt` (keep both seeds).
- [X] T020 [P] Add `HlcService::timestamp_after_and_persist(tx, remote)` in `src/crdt/hlc.rs`: the stamp just after `remote` unless the store persisted a newer one, as the helper spec 003 removed.
- [X] T021 [P] Add `ApplyPolicy::local_signer(&self) -> Option<&dyn SignatureProvider>` with default `None` in `src/crdt/apply/policy.rs`, documented with the trust contract; `SignatureApplyPolicy` returns its provider in `src/crdt/apply/signature_policy.rs`.
- [X] T022 [P] Add `src/crdt/apply/tests/unique_signer.rs`: the clear is stamped by this store just after the newer claim and its signature verifies; a policy without a local signer holds the collision and clears nothing. Both seen failing without T023.
- [X] T023 In `src/crdt/apply/unique.rs`, replace `restamp_row` in `stamp_cleared`/`clear_and_stamp` with the stamp of T020, the HLC map and row HLC update, the dirty mark and `sign_stored_columns` over the cleared columns with the canonical row key; in `resolve_unique` in `src/crdt/apply/phase.rs`, return the refusal unchanged when the policy has no local signer (depends on T020, T021).
- [X] T024 Teach the sync model that a store's clears are writes it made: `Replica::clears` in `tests/sync_model/replica.rs`, recorded after every apply and retry in `tests/sync_model/world.rs`; the "signed and written" property otherwise flags the clear as invented.
- [X] T025 Docs: FR-003 and the assumption in `spec.md`, plan, research R5, data-model, contracts, `README.md` (UNIQUE paragraph, 0.7 upgrade note, signature trust contract).
- [X] T026 Run the quickstart checks of T018 again, with `test-support` as CI does, and the sync model at `PROPTEST_CASES=1000` (SC-001). The first deep run found claims held for a `UNIQUE` value the same batch frees by a delete, a spec 002 ordering fixed on `main` first (#92); its seed is kept in `tests/proptest-regressions/main.txt`.

---

## Dependencies & execution order

- T001 first: nothing else builds without it.
- Phase 2: T002 and T003 in parallel; T004 after T002.
- Phase 3 after Phase 2: tests T005 to T009 in parallel (one file, but independent functions; write them in one pass), then T010 (needs T004), T011 (needs T003), T012.
- Phase 4 after Phase 3 (same test file, same code path).
- Phase 5: T015 after T010 to T012; T016 and T017 in parallel at any time after T003; T018 last.

## Parallel examples

```text
Phase 2:  T002 (row.rs)  ‖  T003 (report.rs + literals)
Phase 5:  T016 (README)  ‖  T017 (policy docs)  ‖  T015 (long model run in background)
```

## Implementation strategy

MVP is Phase 1 to 3: the prototype on the current base with the counter, the
composite-index fix and the move-case guard. Phase 4 only adds tests for
behaviour that already exists. Commits: T001 to T004 as
`refactor(apply)`/`feat(apply)!` (the new field breaks struct literals),
Phase 3 and 4 into the prototype's `feat(apply)!:` commit or one following
it, docs as `docs:`. The PR to `main` waits for the sync-model test PR it
builds on.
