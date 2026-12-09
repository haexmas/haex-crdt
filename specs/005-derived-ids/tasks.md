# Tasks: Derived row keys

**Input**: [spec.md](spec.md), [plan.md](plan.md)

## Phase 1: Setup

- [X] T001 Add the feature `v5` to `uuid` in `Cargo.toml`

## Phase 2: User Story 2 - Run time computes the id (Priority: P1)

**Goal**: `derived_id` in Rust and `crdt_derived_id` in SQL return the same UUID version 5.

**Independent Test**: `src/derived_id/tests.rs` passes on both feature sets.

- [X] T002 [US2] Write the unit tests in `src/derived_id/tests.rs`: fixed vectors for text, integer, real, BLOB,
  `NULL` and a combination; `'1'` and `1` differ; `('ab','c')` and `('a','bc')` differ; two namespaces differ; no
  values, a malformed namespace and NaN are errors; the SQL function equals the Rust function for every type
- [X] T003 [US2] Implement `derived_id` and the SQL function's body in `src/derived_id.rs`, add
  `DERIVED_ID_FUNCTION_NAME` to `src/crdt/columns.rs`, register the function in `open_and_init_db` in
  `src/db/core/init.rs`, export `derived_id` from `src/lib.rs`

## Phase 3: User Story 1 - A migration gives existing rows their derived id (Priority: P1)

**Goal**: a migration can fill an id column with `crdt_derived_id`, and stores converge on derived ids.

**Independent Test**: `src/database/tests/derived_id_rows.rs` passes.

- [X] T004 [US1] In `src/database/tests/derived_id_rows.rs`: a migration that re-keys a table with existing rows to a
  derived id gives the same ids in two stores and opens under the key rule; two stores that insert the same natural
  key concurrently with derived ids converge with nothing held

- [X] T007 [US1] Sign again, on open, the values of a table a migration created or rebuilt whose stored signature
  does not verify, in `src/database/sign_upgrade/mod.rs`, `rows.rs` and `src/crdt/trigger/mod.rs` (FR-008), with the
  tests in `src/database/tests/derived_id_rows.rs`

## Phase 4: Polish

- [X] T005 Describe derived ids in `README.md` (when to use one, the re-keying example, the guessing limit)
- [ ] T006 Run fmt, clippy on both feature sets, rustdoc with `-D warnings`, `.code-checks/check.py` and
  `cargo test --release` on both feature sets

## Dependencies

T001 → T002 → T003 → T004 → T005 → T006. T004 needs the registered SQL function of T003.
