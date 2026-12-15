---

description: "Task list for spec 009: write statements cost what they did before signing"
---

# Tasks: Write statements cost what they did before signing

**Input**: Design documents from `specs/009-write-statement-cost/`

**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/api.md, quickstart.md

**Tests**: requested by the spec (SC-003, SC-004, the acceptance scenarios of US1 to US3) and by the plan's testing
section. Tests live in separate files.

**Organization**: by user story. The baseline measurement comes first, because SC-005 compares against the code before
the change.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an unfinished task)
- **[Story]**: the user story the task belongs to (US1, US2, US3)

---

## Phase 1: Setup (baseline)

**Purpose**: the cost test exists before any change, so its numbers on the unchanged code are the baseline for SC-001,
SC-002 and SC-005.

- [ ] T001 Create the ignored release measurement `tests/write_cost.rs` (module docs give the command of quickstart.md;
  pattern of `tests/statement_cost.rs` and `tests/sign_cost.rs`): the spec's workload (2000 records in one transaction:
  per record one `SELECT` by id, one `INSERT` of 8 columns, three `INSERT`s of 5 columns into synced tables), run with
  a free signer (fixed bytes) and with a signer whose cost is repeated SHA-256 over the preimage calibrated to about
  13 µs per column (`sha2`, no new dependency); plus 2000 one-row transactions with the free signer. Prints the times,
  asserts nothing absolute.
- [ ] T002 Register `[[test]] name = "write_cost"` with `required-features = ["test-support"]` in `Cargo.toml`.
- [ ] T003 Run `cargo test --release --features test-support --test write_cost -- --ignored --nocapture` on the
  unchanged code three times and record the baseline numbers (free signer, costly signer, one-row transactions) in
  `specs/009-write-statement-cost/research.md` under "Measurements behind the spec".

---

## Phase 2: Foundational (blocking prerequisites)

**Purpose**: the transaction HLC fixed once (research R2) and the `write.rs` split. Both block US1; US2 and US3 do not
depend on them.

- [ ] T004 Turn `src/database/write.rs` into a module with a submodule directory `src/database/write/` (keep
  `write.rs` as the module file, add `mod reuse;`) and move `run`'s exec closures into a small helper so that `write.rs`
  stays under 500 lines after US1. No behaviour change; `cargo test --all-features` passes.
- [ ] T005 In `src/db/core/execute/mod.rs`, change `transform_write` to take the transaction's HLC (`Timestamp`)
  instead of calling `tx_scoped_hlc`, and make `tx_scoped_hlc` the one-time step: read `current_hlc()`, align the
  `HlcService`, persist the timestamp and call `ConnectionContext::mark_write_pending`
  (`src/db/connection_context.rs`). Only caller: `CrdtTransaction::prepare`.
- [ ] T006 In `src/database/write.rs`, add `transaction_hlc: Option<Timestamp>` to `CrdtTransaction` (constructor
  `run_write`) and a private `transaction_hlc()` that calls `tx_scoped_hlc` the first time and returns the stored value
  afterwards; `prepare` passes it to `transform_write`.
- [ ] T007 Add `src/database/tests/statement_reuse.rs` (registered in `src/database/tests/mod.rs`) with the first test,
  FR-005: a transaction whose first statement writes no row (an `UPDATE … WHERE` matching nothing), then writes to two
  synced tables, stamps one HLC on every written column and row, equal to the literal in the rewritten text.

**Checkpoint**: `cargo test --all-features` and `cargo test --no-default-features --features test-support` pass.

---

## Phase 3: User Story 1 - A repeated statement costs only its execution (Priority: P1) MVP

**Goal**: a statement text that comes again within a transaction is not parsed, rewritten or compiled again; every
per-call check stays.

**Independent Test**: `tests/write_cost.rs` with the free signer drops from the baseline toward SC-001 (≤ 0.45 s on the
machine of the measurements); the store-level tests show identical results with and without reuse.

### Tests for User Story 1

- [ ] T008 [P] [US1] Unit tests of the reuse table in `src/database/write/reuse_tests.rs`: a stored `SELECT` and a
  stored write are found by their exact text; a lookup of another text misses; `clear` empties it; a write entry
  carries `charges = true`, a `SELECT` entry `charges = false`.
- [ ] T009 [P] [US1] Store-level tests in `src/database/tests/statement_reuse.rs` for the acceptance scenarios of US1:
  (1) the same `INSERT` 2000 times with different parameters gives the same rows, stamps and signatures as 2000
  separate statement texts; (2) a statement, then `ALTER TABLE … ADD COLUMN` and a rename of a column of a synced
  table, then the same statement again: the second run sees the new schema (writes the added column's stamp, the
  renamed column under its new name); (3) a statement the crate refuses (a write to a CRDT meta column, an update of a
  primary key) is refused on every one of three calls; (4) a statement whose parameters exceed the size limit on its
  third run fails there with the size error, and the rows of the first two runs are rolled back with their pending
  columns as spec 006 states; (5) `copy_rows_verbatim` between two runs of a statement clears the table.

### Implementation for User Story 1

- [ ] T010 [US1] Create the reuse table in `src/database/write/reuse.rs` (data-model.md): private map from statement
  text to the prepared result (rewritten SQL and `charges: bool`), with `get`, `insert` and `clear`.
- [ ] T011 [US1] Extend `CrdtTransaction::prepare` in `src/database/write.rs` per the plan's design: look up the table
  first (charge the call's parameters when `charges`); otherwise parse; store a `SELECT` unchanged; clear the table for
  any statement that is not `SELECT`, `INSERT`, `UPDATE` or `DELETE` and never store it; for the three write kinds run
  every 0.6.5 step (`reject_primary_key_update`, `charge`, `check_alter`, local-mode test, `transform_write` with
  `transaction_hlc()`) and store the result. A refused statement is never stored.
- [ ] T012 [US1] Clear the reuse table in `copy_rows_verbatim` in `src/database/write.rs`.
- [ ] T013 [US1] Run statements through `Connection::prepare_cached` in `run` (execute and `query_row` closures) in
  `src/database/write.rs` and in `query_rows` in `src/database/read.rs`.
- [ ] T014 [US1] Set the statement cache capacity to 64 when the connection is opened in `src/db/core/init.rs`
  (`set_prepared_statement_cache_capacity`).
- [ ] T015 [US1] Run `tests/write_cost.rs` in release (free signer) and record the numbers after US1 in
  `specs/009-write-statement-cost/research.md`.

**Checkpoint**: both feature sets pass; the free-signer time is measurably lower than the baseline.

---

## Phase 4: User Story 2 - A large commit signs on all cores (Priority: P1)

**Goal**: the default `sign_columns` spreads 256 or more preimages over the available cores, in order, with the error of
the earliest failing chunk.

**Independent Test**: `tests/write_cost.rs` with the costly signer is at most half of its baseline (SC-002); the unit
tests show order, threshold and error.

### Tests for User Story 2

- [ ] T016 [P] [US2] Tests of the default in `src/signature/tests/sign_columns.rs` (registered from
  `src/signature/tests.rs`): (1) 10,000 preimages are signed in order, result `i` equals `sign_column(preimage i)`;
  (2) below 256 preimages every `sign_column` call runs on the calling thread (record the thread id); (3) at or above
  256 preimages and more than one core, more than one thread signs; (4) a provider that fails for two columns in
  different chunks returns the error of the earlier column's chunk; (5) a provider that overrides `sign_columns` is
  called once per commit with all preimages (through a commit in a store).
- [ ] T017 [P] [US2] SC-003 test in `src/database/tests/statement_reuse.rs`: after a transaction of more than 256
  columns that reuses statements and signs on several threads, every stored signature equals the test signer's
  signature of that column's preimage as the row holds it.

### Implementation for User Story 2

- [ ] T018 [US2] Implement the parallel default of `SignatureProvider::sign_columns` in `src/signature.rs` per research
  R4: below 256 or on one core sign in order on the calling thread; otherwise contiguous chunks of
  `ceil(n / available_parallelism)` signed on `std::thread::scope` threads, joined in chunk order, earliest failing
  chunk's error returned, a panic propagates.
- [ ] T019 [US2] Document the concurrent default on `sign_columns` in `src/signature.rs` per contracts/api.md: the
  default may call `sign_column` from several threads at once; a provider that must not be called concurrently
  overrides `sign_columns`.
- [ ] T020 [US2] Run `tests/write_cost.rs` in release (costly signer) and record the numbers after US2 in
  `specs/009-write-statement-cost/research.md`.

**Checkpoint**: both feature sets pass; the costly-signer time is at most half of the baseline.

---

## Phase 5: User Story 3 - Storing the signatures costs little per column (Priority: P2)

**Goal**: `sign_rows` builds its SQL once per table and column set and writes the signature patch directly.

**Independent Test**: the commit share of the free-signer run drops; SC-003 and the suite stay green.

- [ ] T021 [US3] In `src/crdt/sign/commit.rs`, build the `SELECT` of `read_row` and the `UPDATE` of
  `write_signatures` once per table and column set instead of once per row, and write the patch as a JSON string
  directly (hex written into it) instead of through a `serde_json::Map`; keep the `json_patch` merge so signatures of
  other columns of the row stay. Callers `sign_pending` and `sign_stored_columns` unchanged.
- [ ] T022 [US3] Measure the commit's signature storage per column before and after T021 (free signer, the commit part
  of `tests/write_cost.rs`), record it in `specs/009-write-statement-cost/research.md` (R5 open point), and if it is
  not at most half, amend FR-008 in `specs/009-write-statement-cost/spec.md` to the measured value without changing
  the stored format.

**Checkpoint**: both feature sets pass.

---

## Phase 6: Polish & Cross-Cutting Concerns

- [ ] T023 [P] Describe the parallel default of `sign_columns` and the per-transaction reuse in `README.md`, where
  signing and the write path are described.
- [ ] T024 Run the whole check of quickstart.md: `cargo test --all-features`,
  `cargo test --no-default-features --features test-support`, `cargo clippy --all-targets --all-features -- -D
  warnings`, `cargo fmt --check`, and the ignored cost tests `sign_cost`, `statement_cost` and `write_cost` in release.
- [ ] T025 Check that every changed source file is under 500 lines (`wc -l`) and that no committed file holds a local
  absolute path or a secret.
- [ ] T026 Record the final numbers against SC-001, SC-002 and SC-005 in `specs/009-write-statement-cost/research.md`.

---

## Dependencies & Execution Order

- **Phase 1** first: the baseline must be measured on unchanged code.
- **Phase 2** blocks US1 (reuse needs the fixed transaction HLC and the module split). US2 and US3 do not depend on it.
- **US1, US2, US3** touch different files (`src/database/write*` and `read.rs`; `src/signature*`;
  `src/crdt/sign/commit.rs`) and can be built in any order after Phase 1. T017 (SC-003) belongs to US2 but runs best
  after US1, since it checks signatures after reuse.
- Measurements (T015, T020, T022) run after their story's implementation.
- **Phase 6** after all stories.

### Parallel opportunities

- T008 and T009 (tests of US1) in parallel; T016 and T017 (tests of US2) in parallel.
- US2 (T016, T018, T019) can be developed in parallel with US1 (different files).
- T023 in parallel with T024 and T025.

### Parallel example: User Story 2

```text
Task: "Tests of the default in src/signature/tests/sign_columns.rs"
Task: "SC-003 test in src/database/tests/statement_reuse.rs"
```

## Implementation Strategy

- **MVP**: Phase 1, Phase 2, US1. That alone removes the recompiling and reparsing (about half of the free-signer time).
- **Then** US2 (the largest share with a real signer), then US3.
- Each story is a `perf(sync): …` commit (tests in the same commit); the measurements go into research.md with them.
  One PR for the spec, release as a patch.
