# Tasks: Linear statement cost in large write transactions

**Input**: Design documents from `specs/006-statement-signing-cost/`

**Prerequisites**: plan.md, spec.md, research.md, data-model.md, quickstart.md

**Tests**: requested by the spec (acceptance scenarios of US1 and US2, SC-001, SC-003).

## Format: `[ID] [P?] [Story] Description`

## Phase 1: Setup

- [X] T001 Register the ignored cost test as `[[test]] name = "statement_cost"` with `required-features =
      ["test-support"]` in `Cargo.toml`

## Phase 2: Foundational (blocks both stories)

- [X] T002 Make `PendingRow::add` return what it changed (column appended; HLC cleared with its previous value) and
      route every change of `SigningState::record_stamp` / `record` through one private method in
      `src/crdt/sign/pending.rs`, with no change in behaviour

**Checkpoint**: `cargo test` passes unchanged.

## Phase 3: User Story 2 - A failed statement leaves exactly what it found (Priority: P1)

**Goal**: a failed statement undoes exactly its own stamps, using the statement journal.

**Independent Test**: the unit tests compare the state after `undo_statement` with a clone taken before
`begin_statement`. The store-level test commits a transaction with a failed statement and compares its signatures.

- [X] T003 [P] [US2] Unit tests for the journal in `src/crdt/sign/tests/pending_statement.rs`, registered in
      `src/crdt/sign/tests.rs`. Each test covers one case: new rows, new columns of pending rows, a cleared HLC, a
      failure before any stamp, two failures in a row, a success between two failures, a journal dropped by `take` /
      `clear` / `rename_table` / `retain_tables`, and immediate mode
- [X] T004 [US2] Add `StatementJournal`, the undo entries and `begin_statement` / `end_statement` / `undo_statement`
      to `SigningState`; drop the journal in `take`, `clear`, `rename_table` and `retain_tables`, all in
      `src/crdt/sign/pending.rs`. Invariant (data-model.md): "after `undo_statement`, `rows` and `index` equal their
      values at `begin_statement`, with `deferred` unchanged"
- [X] T005 [US2] Add `begin_statement_signing`, `end_statement_signing` and `undo_statement_signing` to
      `ConnectionContext`, with the poisoned-mutex handling of its other signing methods, in
      `src/db/connection_context.rs`
- [X] T006 [P] [US2] Store-level tests in `src/database/tests/failed_statement_signing.rs`, registered in
      `src/database/tests/mod.rs`:
      - a statement stamps columns of a new row and of a row already pending, then fails on a `UNIQUE` violation; the
        transaction continues and commits, and its signatures and HLC maps equal those of a store that never ran the
        failed statement;
      - a failed schema statement still restores the pending state (FR-004)

## Phase 4: User Story 1 - A bulk write takes time in proportion to its size (Priority: P1)

**Goal**: a statement that is not a schema change no longer clones the pending state.

**Independent Test**: `tests/statement_cost.rs` in release mode, where the last 500 of 3000 rows take at most twice
as long as the first 500.

- [X] T007 [P] [US1] Ignored cost test in `tests/statement_cost.rs`: 3000 rows, each inserted and then updated, in one
      transaction; it prints the time of the first and the last 500 rows and asserts a ratio of at most 2 (SC-001)
- [X] T008 [US1] In `CrdtTransaction::run` (`src/database/write.rs`), take `snapshot_signing` only for a schema
      statement. For every other statement, begin a statement journal before it runs; after it, call
      `undo_statement_signing` on failure and `end_statement_signing` on success, after
      `remove_pending_for_missing_tables` for a dropped table
- [X] T009 [US1] Run T007 in release mode (expect ratio ≤ 2) and `sign_cost` (expect no slower than
      `specs/003-signed-changes/cost.md`), and record both results in `specs/006-statement-signing-cost/quickstart.md`

**Checkpoint**: both stories work; `cargo test` and `cargo test --all-features` pass.

## Phase 5: Polish

- [X] T010 `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, file sizes ≤ 500 lines
- [X] T011 Update the doc comments of `snapshot_signing` / `restore_signing` (schema statements only) and of the
      statement loop in `src/database/write.rs` and `src/db/connection_context.rs`
- [ ] T012 Commit as `fix(sync): undo a failed statement's stamps without copying the pending state`. Push, open the
      PR, trigger `@coderabbitai review`, and merge with a Conventional-Commits merge subject. release-plz then opens
      the PR for 0.6.2. Every outward step needs the operator's confirmation

## Dependencies

- T001 before T007.
- T002 before T004.
- T004 before T005, and T005 before T008.
- T003 and T006 are written before their implementation (TDD). They fail to compile or fail until T004 and T005 exist.
- US1 (T008) depends on US2 (T004, T005): without the journal, the clone cannot be removed.

## Parallel Example

T003, T006 and T007 touch separate new files and can be written together.

## Implementation Strategy

1. Phases 1 and 2.
2. US2 (the journal, exact undo).
3. US1 (switch the statement loop to the journal and measure).
4. Polish and PR.

The fix is one patch release.
