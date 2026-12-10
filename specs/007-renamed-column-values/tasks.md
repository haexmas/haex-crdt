# Tasks: Renamed columns keep their values in sync

**Input**: Design documents from `specs/007-renamed-column-values/`

**Prerequisites**: plan.md, spec.md, research.md, data-model.md, quickstart.md

**Tests**: requested by the spec (acceptance scenarios of US1 and US2, SC-001, SC-002, SC-004).

## Format: `[ID] [P?] [Story] Description`

## Phase 1: Setup

None: no dependency, configuration or new test target.

## Phase 2: Foundational (blocks both stories)

- [X] T001 Add `renamed_columns: Vec<(String, String)>` to `SchemaChange::Altered` and read it in `SchemaChange::of`
      with a new helper `renamed_columns(operations)` beside `added_columns` and `renamed_to`, in
      `src/database/schema.rs`; adapt every match on `SchemaChange::Altered` (`src/database/write.rs`, tests); no
      change in behaviour yet
- [X] T002 Create `src/database/schema/renamed_columns.rs` with `move_renamed_columns(tx, table, renames)`: per
      rename, for every row whose HLC map has an entry under `old` (matched case-insensitively), one `UPDATE` that
      sets the HLC map's `new` to that HLC and removes `old`, removes the signature under `old` and sets the signature
      under `new` with `SIGN_FUNCTION_NAME(table, new, hlc, "new", pk…)`, following `baseline_added_columns`; rows
      without an entry are not touched (data-model.md "The move"); register it as a submodule of `schema`
- [X] T003 Add `SigningState::rename_column(table, old, new)` in `src/crdt/sign/pending.rs` (replaces `old` by `new`
      in every pending row of `table`, drops a duplicate, drops the statement journal like `rename_table`) and
      `ConnectionContext::rename_pending_column` with the poisoned-mutex handling of `rename_pending_table`, in
      `src/db/connection_context.rs`

**Checkpoint**: `cargo test` passes unchanged.

## Phase 3: User Story 1 - A renamed column's values reach the other devices (Priority: P1)

**Goal**: after a rename, every existing value ships under the new name with its HLC and a valid signature, in
schema-mode writes and in consumer migrations.

**Independent Test**: one store writes rows, renames a column, and a second store with the new schema applies
everything it scans; the second store holds every value under the new name with the original HLC, and every scanned
change verifies.

- [X] T004 [P] [US1] Store tests in `src/database/tests/renamed_columns.rs`, registered in
      `src/database/tests/mod.rs`, each one case:
      - a schema-mode `RENAME COLUMN tag TO label`: the scan lists `label` for every row with the HLC `tag` had, every
        change verifies, no change is listed under `tag`; a second store with the renamed schema applies the scan and
        holds every value (SC-001 with 1000 rows);
      - a failed rename (the statement errors after the table had rows) and a rolled-back transaction: the HLC map and
        signatures still use `tag` (FR-006);
      - a column written and renamed in one transaction: after commit its signature is under the new name and verifies
        (FR-005);
      - `a`→`b`→`c` in one transaction, and a swap of two columns through a temporary name;
      - a column rename together with a table rename, and a rename together with an added column (the added one gets
        the baseline, the renamed one keeps its HLC);
      - a rename of a CRDT metadata column stays refused
- [X] T005 [P] [US1] Migration-path tests in `src/database/tests/migration_column_rename.rs`, registered in
      `src/database/tests/mod.rs`, following `migration_rename.rs`: a consumer migration that renames a column, applied
      at open and through `apply_migrations`; the scan lists the new name with the old HLC and every change verifies;
      the renamed column gets no baseline HLC (FR-002, FR-004); a column written in the same migration before the
      rename is signed under the new name
- [X] T006 [US1] In `schema::complete` (`src/database/schema.rs`), call `move_renamed_columns` for the renamed columns
      before the triggers are set up and the baseline runs (research R3); in `CrdtTransaction::run`
      (`src/database/write.rs`), after a successful schema statement with renamed columns, call
      `rename_pending_column` for each (research R4)
- [X] T007 [US1] In `execute_statements` (`src/db/migrations/engine.rs`), for a consumer migration, parse each
      statement's `ALTER TABLE … RENAME COLUMN` on a synced table (with `crdt_table`), call `move_renamed_columns`
      right after the statement runs, and return the migration's renames; pass them to `BeforeCommit`
      (`dyn Fn(&Transaction, &[ColumnRename])`); `run_migrations` ignores them; `apply_migrations`
      (`src/database/mod.rs`) calls `rename_pending_column` for each before `sign_pending`
- [X] T008 [US1] Make T004 and T005 pass

**Checkpoint**: US1 acceptance scenarios 1–4 hold.

## Phase 4: User Story 2 - A rename is not a new write (Priority: P1)

**Goal**: a rename changes no HLC and sends nothing extra.

**Independent Test**: two stores run the same rename and exchange their scans; nothing is listed because of the
rename, and a real edit wins by its own time.

- [X] T009 [P] [US2] Two-store tests in `src/database/tests/renamed_columns_two_stores.rs`, registered in
      `src/database/tests/mod.rs`, following `added_column_baseline.rs`: (a) both stores hold the same rows, both run
      the same rename, each applies the other's scan from its progress: no change is listed because of the rename and
      no value changes (SC-002); (b) store A wrote `tag` after store B's last write of it, both rename and exchange:
      both hold A's value (US2 scenario 2)
- [X] T010 [US2] Make T009 pass (expected without code beyond Phase 3, research R1)

Deviations found while implementing:

- While signing is deferred, `haex_sign_column` records the column as pending instead of signing, so the move leaves the
  new name pending; the next rename in the same transaction must carry it along (T003/T006 cover this, the chained test
  shows it).
- A column renamed to a `_no_sync` name loses its records (and its pending entry); one renamed from such a name gets the
  baseline of an added column. Both follow from the scanner never shipping `_no_sync` columns.
- `column_renames` takes only unqualified or `main` tables; the engine moves only for tables `crdt_table` reports.

Review of PR #108 (CodeRabbit and a local review), fixed:

- The engine sets up a table's own triggers again right after each rename, so a later statement of the same migration
  stamps the new name (a table that still carries the triggers of an earlier name keeps them for the table-identity
  re-signing).
- Pending columns follow each rename right after its statement (`MigrationHooks::renamed`), not all at the migration's
  end.
- `SigningState::rename_column` no longer takes the renamed entry for its own duplicate (a rename that changes only the
  case).
- The old column is resolved to its stored name before the statement runs; `_no_sync` is decided on that name.
- `apply_migrations` baselines no renamed destination, but does baseline a column added under a name a rename freed (its
  commit hook moved to `src/database/migration_commit.rs`).
- A new name that is not a safe identifier is refused before the move; a rename sqlparser cannot read is refused in a
  migration; a failed gate restore no longer hides the move's error.
- Second review: a rename that does not even tokenize is refused when its text holds `ALTER` and `RENAME`; a
  `ROLLBACK TO` a savepoint after a column rename in the same migration is refused instead of tracking savepoints (the
  rename's records and pending columns moved at once, a rollback would undo only the SQL); after a rename, a statement that does not tokenize is refused as well, since it could hide such a rollback.
- Not changed: `run_migrations` on a raw connection needs `haex_sign_column` for a rename in a synced table, as the
  table's triggers already do for any write to it.

**Checkpoint**: US2 acceptance scenarios hold.

## Phase 5: Polish & Cross-Cutting Concerns

- [X] T011 `nix develop --command cargo test` and `cargo test --all-features`; `cargo clippy --all-targets
      --all-features -- -D warnings`; `cargo fmt --check`; every touched source file under 500 lines
- [X] T012 [P] Document the rename behaviour in the crate's user-facing docs (README section on schema changes and
      signatures, where table renames are described); prettier on every touched md
- [X] T013 Consumer check of quickstart.md: point haex-vault's worktree at this branch locally and run its two ignored
      rename tests with `--ignored`; record the result in quickstart.md

## Dependencies & Execution Order

- Foundational T001 → T002, T003 (T002 and T003 touch different files and can run in parallel after T001).
- US1: T004 and T005 (tests) before T006 and T007; T008 closes it.
- US2 depends on US1 (it checks the same move); T009 can be written in parallel with T004/T005.
- Polish after both stories.

## Implementation Strategy

US1 is the fix and the MVP. US2 adds no code if R1 holds; its tests guard the "no new write" guarantee.
