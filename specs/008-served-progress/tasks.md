# Tasks: Served progress stays below held groups

**Input**: Design documents from `specs/008-served-progress/`

**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/api.md, quickstart.md

**Tests**: requested by the spec (acceptance scenarios of US1 and US2, SC-001, SC-002, SC-004).

## Format: `[ID] [P?] [Story] Description`

## Phase 1: Setup

None: no dependency, configuration or new test target.

## Phase 2: Foundational (blocks both stories)

- [X] T001 Draw the lowering loop out of `begin_pull` into `lower_below(vector: &mut ProgressVector, bounds:
      BTreeMap<Uuid, String>)` in `src/crdt/progress.rs` (an origin of the vector at or beyond its bound goes to
      `just_below(bound)`, or is removed when that is `None`; origins the vector lacks stay absent) and call it from
      `begin_pull`; no change in behaviour
- [X] T002 Add `store::oldest_per_origin(conn) -> BTreeMap<Uuid, String>` in `src/crdt/hold/store.rs`: `SELECT origin,
      hlc` of every held group, the oldest per origin by `hlc_order::compare`, without reading the changes

**Checkpoint**: `cargo test` passes unchanged.

## Phase 3: User Story 1 - A peer is never told it has what the store only holds (Priority: P1)

**Goal**: the served progress stays below every held group of its origin.

**Independent Test**: a store holds a later group of an origin whose earlier groups it applied; its served progress for
that origin is just below the held group, its progress at or beyond it.

- [X] T003 [US1] Tests in `src/database/tests/served_progress.rs` (registered in `src/database/tests/mod.rs`): a held
      group caps its origin below it and at or above the applied groups before it; several held groups cap below the
      oldest; another origin is unchanged; a three-store test (origin, relay that holds a group for a table it lacks,
      receiver with the table) in which the receiver takes over the relay's served progress, then pulls from the
      origin with `begin_pull`, and ends with every group (SC-001)
- [X] T004 [US1] Add `progress::served(conn)` in `src/crdt/progress.rs` (`read`, then `lower_below` with
      `store::oldest_per_origin`) and `Database::served_progress()` in `src/database/held.rs` through `in_transaction`,
      documented as in `contracts/api.md`
- [X] T005 [US1] Make T003 pass

**Checkpoint**: US1 acceptance scenarios 1–4 hold.

## Phase 4: User Story 2 - The cap lifts once the store can deliver (Priority: P1)

**Goal**: nothing stays capped once the held group is gone.

**Independent Test**: hold a group, let it apply through a migration that adds its table; the served progress equals
the progress again.

- [X] T006 [US2] Tests in `src/database/tests/served_progress.rs`: the cap lifts after the held group applies (a
      migration adds its table) and after `discard_held`; a store with nothing held serves exactly its progress
      (SC-002); a held group with time 0 drops its origin; an origin the progress lacks stays absent
- [X] T007 [US2] Make T006 pass (no code expected beyond T004)

**Checkpoint**: US2 acceptance scenarios 1–3 hold.

## Phase 5: Polish

- [X] T008 [P] README: in the held-changes section, a consumer that serves pulls reports `served_progress()`, not
      `progress()`; CHANGELOG is written by release-plz
- [X] T009 `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test` and
      `cargo test --all-features`; files under 500 lines
- [ ] T010 Commit `fix(sync): serve progress only up to what is not held`, push, open the PR, request the CodeRabbit
      review and address it

## Dependencies & Execution Order

- T001, T002 → T003 → T004 → T005 → T006 → T007 → T008–T010.
- T001 and T002 touch different files and can run in parallel.

## Implementation Strategy

US1 is the fix; US2 proves the cap is not sticky. Both land in one commit with the README note.

## Review follow-up

- [X] T011 Floors cap the served progress too (`progress::served` combines `floors` and held groups with `lower_to`,
      shared with `begin_pull`); test in `src/crdt/progress/tests.rs`; contract, spec, data model, README and doc comment
      name the floor and the exclusion around the read and the scan
