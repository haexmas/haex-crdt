# Implementation Plan: Renamed columns keep their values in sync

**Branch**: `007-renamed-column-values` | **Date**: 2026-12-10 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/007-renamed-column-values/spec.md`

## Summary

Every synced row keeps, per column, an HLC in `haex_column_hlcs_no_sync` and a signature in the signatures map, both
keyed by the column name. `ALTER TABLE … RENAME COLUMN` renames the SQL column but leaves both keys under the old name,
so the scanner never lists the column again and the signature covers a name that no longer exists.

The fix moves each row's two entries from the old to the new name right after the rename, in the same transaction, and
signs the value again under the new name with the unchanged HLC. It does that in both places where a consumer runs a
rename: a schema-mode write (`CrdtTransaction`), where the statement is already parsed into a `SchemaChange`, and the
migration engine, which runs consumer migrations at open and through `apply_migrations` and parses each statement
anyway. Columns a transaction stamped before renaming them are renamed in the pending signing state too, so the commit
signs them under the new name. Because the moved entries exist before the migration's added-column baseline runs, a
renamed column no longer counts as added.

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher), sqlparser (already used for schema statements). No new
dependency.

**Storage**: the existing per-row JSON maps `haex_column_hlcs_no_sync` and the column signatures. No new table or
column, no migration.

**Testing**: `cargo test` on both feature sets.

- Store tests in `src/database/tests/renamed_columns.rs`: schema-mode rename, failed rename, pending column renamed in
  the same transaction, chained and swapped renames, rename plus table rename, rename plus added column.
- Migration tests beside the existing migration tests: a consumer migration that renames a column, run at open and
  through `apply_migrations`.
- A two-store test: the values reach a store that asks for everything, with their HLCs, and every signature verifies;
  two stores that both rename send nothing because of it.

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`)

**Performance Goals**: one `UPDATE` per renamed column over the table's rows, inside the schema change; signing cost
as for a table rename (one signature per row with a record for that column).

**Constraints**:

- Source files stay under 500 lines: `schema.rs` has 449, `write.rs` 483, `database/mod.rs` 489. The new logic goes
  into a new file `src/database/schema/renamed_columns.rs`; the three existing files change by a few lines each.
- Tests live in separate files.
- No public API change; patch release 0.6.3.

**Scale/Scope**: tables with tens of thousands of rows; a migration renames a handful of columns.

## Constitution Check

`.specify/memory/constitution.md` is the unfilled template; the governing text is the spaex constitution
(`.spaex/constitution.md`).

- **Reuse before new code**: see Reuse. The new function follows `baseline_added_columns` and the table-rename
  re-signing; nothing existing moves a record from one key to another.
- **Files ≤ 500 lines, tests in separate files**: yes, see Constraints.
- **No new dependency**: yes.
- **Conventional Commits, PR, merge without squash**: yes. The fix is `fix(sync): ...`, which release-plz reads as a
  patch.
- **No agent attribution, no secrets, no local absolute paths in committed files**: yes.

No violation.

## Reuse

**Reused as it is**

- The SQL pattern of `schema::baseline_added_columns` (`src/database/schema.rs:213`): one `UPDATE` per column that
  rewrites `haex_column_hlcs_no_sync` with `json_set` and the signatures with `SIGN_FUNCTION_NAME(table, column, hlc,
  "column", pk…)`. The new function uses the same shape.
- `schema::release` / `schema::rollback` (the schema-change savepoint): a failed rename rolls back the move (FR-006).
- `crdt_table`, `get_table_schema` (`crdt::trigger`): whether a table is synced, and its key columns.
- `remove_pending_for_missing_tables` in `apply_migrations`' commit hook (`src/database/mod.rs:323`): the model for
  adjusting the pending state there.

**Extended**

- `SchemaChange::Altered` and `SchemaChange::of` (`src/database/schema.rs:66-92`) gain
  `renamed_columns: Vec<(String, String)>`, read by a new helper `renamed_columns(operations)` beside `added_columns`
  and `renamed_to`. Callers: `CrdtTransaction::run` in `src/database/write.rs` and `schema::complete`.
- `schema::complete` (`src/database/schema.rs:175`) moves the records of renamed columns before it sets up the
  triggers and the baseline.
- `SigningState` (`src/crdt/sign/pending.rs:280`) gains `rename_column(table, old, new)` beside `rename_table`, and
  `ConnectionContext` gains `rename_pending_column` (`src/db/connection_context.rs:231`). Callers: `write.rs` after a
  successful schema statement, and `apply_migrations`' commit hook.
- The statement loop of the migration engine (`execute_statements`, `src/db/migrations/engine.rs:286`): for a consumer
  migration (`transform_ddl`), after a statement that renames a column of a synced table, it moves the records, and it
  returns the migration's renames.
- `BeforeCommit` (`src/db/migrations/engine.rs:83`) receives those renames. Callers: `run_migrations` (ignores them)
  and `apply_migrations` (renames the pending columns).

**New**

- `move_renamed_columns(tx, table, renames)` in `src/database/schema/renamed_columns.rs`: per rename, one `UPDATE`
  that moves the HLC entry, removes the old signature entry and signs the value under the new name with the moved HLC,
  for rows that have an entry under the old name. Candidates looked at: `baseline_added_columns` sets only missing
  entries with a fixed HLC, and `resign_table_identity` re-signs whole tables after a table rename; neither moves a key.
- The tests listed under Testing.

## Project Structure

### Documentation (this feature)

```text
specs/007-renamed-column-values/
├── plan.md              # This file
├── research.md          # Decisions R1–R6
├── data-model.md        # Column record and its move
├── quickstart.md        # How to check the fix
├── checklists/requirements.md
└── tasks.md             # /speckit-tasks
```

No `contracts/`: the public API, the wire format and the signature format do not change (FR-007).

### Source Code (repository root)

```text
src/
├── database/
│   ├── schema.rs                    # SchemaChange gains renamed_columns; complete() moves them
│   ├── schema/renamed_columns.rs    # new: move_renamed_columns
│   ├── write.rs                     # renames the pending columns after a successful rename
│   ├── mod.rs                       # apply_migrations: renames the pending columns per migration
│   └── tests/renamed_columns.rs     # new store tests
├── crdt/sign/pending.rs             # SigningState::rename_column
├── db/connection_context.rs         # rename_pending_column
└── db/migrations/engine.rs          # moves records after a rename; passes renames to BeforeCommit
tests/ or src/db/migrations/tests/   # migration-path tests (beside the existing ones)
```

**Structure Decision**: one library crate; the change follows the existing split between schema handling
(`database/schema*`), the pending signing state (`crdt/sign`) and the migration engine (`db/migrations`).

## Complexity Tracking

No constitution violation to justify.
