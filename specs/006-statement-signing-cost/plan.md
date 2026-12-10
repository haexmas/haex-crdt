# Implementation Plan: Linear statement cost in large write transactions

**Branch**: `006-statement-signing-cost` | **Date**: 2026-12-10 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/006-statement-signing-cost/spec.md`

## Summary

`CrdtTransaction::run` clones the whole `SigningState` before every statement (`snapshot_signing`) so a failed
statement can put it back (`restore_signing`). The clone copies every pending row and the row index, so its cost grows
with the transaction and a transaction of N statements costs O(N²).

The fix replaces the clone, for every statement that is not a schema change, with a **statement journal** inside
`SigningState`. It holds the number of pending rows when the statement began and one undo entry for each change that
the statement makes to a row that was already pending. On failure, the transaction replays the undo entries backwards
and cuts the rows back to that number. On success, it drops the journal. Both cost time in proportion to what the
statement itself stamped. Schema statements keep the full snapshot: they are rare, and the rename of a pending table
happens inside them.

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher). No new dependency.

**Storage**: none changed. The pending state lives in memory for the length of one transaction.

**Testing**: `cargo test` on both feature sets.

- Unit tests of the journal in `src/crdt/sign/tests/pending_statement.rs`.
- A store-level test in `src/database/tests/failed_statement_signing.rs`: a statement fails after stamping, and the
  transaction continues and commits.
- An ignored cost test in `tests/statement_cost.rs`: early against late statements of one large transaction.

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`)

**Performance Goals**: SC-001: the last 500 of 3000 rows of one transaction take at most twice as long as the first
500. SC-004: the 10,000-row cost check of spec 003 is no slower.

**Constraints**:

- Source files stay under 500 lines; `src/database/write.rs` has 471, so the new logic goes into `pending.rs` and
  `connection_context.rs`, and `write.rs` changes by only a few lines.
- Tests live in separate files.
- No public API change; patch release 0.6.2.

**Scale/Scope**: one transaction with tens of thousands of stamped rows.

## Constitution Check

`.specify/memory/constitution.md` is the unfilled template; the governing text is the spaex constitution
(`.spaex/constitution.md`).

- **Reuse before new code**: the graph (`graphify query`) shows no existing undo or journal for the pending state. The
  state, its context wrappers and the statement loop are extended (see Reuse). The only new type is the journal, which
  is private to `pending.rs`.
- **Files ≤ 500 lines, tests in separate files**: yes, see Constraints.
- **No new dependency**: yes.
- **Conventional Commits, PR, merge without squash**: yes. The fix is `fix(sync): ...`, which release-plz reads as a
  patch.
- **No agent attribution, no secrets, no local absolute paths in committed files**: yes.

No violation.

## Reuse

**Reused as it is**

- `SigningState::take`, `clear` (`src/crdt/sign/pending.rs:164`, `:171`): the end of a transaction. They also drop the
  journal, see Extended.
- `ConnectionContext::snapshot_signing` / `restore_signing` (`src/db/connection_context.rs:188`, `:197`): stay as
  they are for schema statements.
- `sign_cost.rs` (`tests/sign_cost.rs`): the cost check of spec 003, for SC-004.

**Extended**

- `SigningState` (`src/crdt/sign/pending.rs:73`) gains a `journal: Option<StatementJournal>` and three methods:
  `begin_statement`, `end_statement` and `undo_statement`. `record_stamp` and `record` add a column or clear a row's
  HLC through one private method that writes an undo entry when the row was pending before the statement.
  `take`, `clear`, `rename_table` and `retain_tables` drop the journal, because they renumber or remove rows. Their
  callers do not change: `rename_table` runs only in schema statements, which use the snapshot, and `retain_tables`
  runs only after a statement succeeded.
- `PendingRow::add` (`pending.rs:47`) returns what it changed (column added, HLC cleared together with its previous
  value), so that `SigningState` can record it. Its only caller is `SigningState`.
- `ConnectionContext` (`src/db/connection_context.rs`) gains `begin_statement_signing`, `end_statement_signing` and
  `undo_statement_signing`, with the same poisoned-mutex handling as its other signing methods.
- `CrdtTransaction::run` (`src/database/write.rs:151`) takes the snapshot only for a schema statement. Otherwise it
  begins a statement journal and, after the statement, ends it or undoes it. Its callers `execute`, `query_map`,
  `query_with_columns` and `query_row` do not change.

**New**

- `StatementJournal` and its undo entries, private in `src/crdt/sign/pending.rs`. Candidates looked at: the snapshot
  (the clone this removes) and `retain_tables` (rebuilds the whole index, O(N)). Neither can be extended into an O(1)
  mark.
- Tests: `src/crdt/sign/tests/pending_statement.rs`, `src/database/tests/failed_statement_signing.rs`,
  `tests/statement_cost.rs`.

## UI Building Blocks

design: this feature has no user-facing UI, nothing to check.

## Design

See [research.md](research.md) for the decisions and [data-model.md](data-model.md) for the journal.

**Statement loop** (`CrdtTransaction::run`):

```text
prepare
if schema statement: snapshot = snapshot_signing()      (as in 0.6.1)
else:                begin_statement_signing()
run the statement
if not schema:
    drops_table and ok -> remove_pending_for_missing_tables  (drops the journal)
    err -> undo_statement_signing()
    ok  -> end_statement_signing()
else: as in 0.6.1 (restore_signing(snapshot) on failure)
```

**Undo.** The undo entries are replayed in reverse order:

- an added column is popped from its row;
- a cleared HLC gets its previous value back.

Then every row from the mark onward is removed from the index, and the rows are cut back to the mark. Rows from the
mark onward were created by the failed statement, so their columns need no undo entries.

## Project Structure

### Documentation (this feature)

```text
specs/006-statement-signing-cost/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── checklists/requirements.md
└── tasks.md            (/speckit-tasks)
```

No `contracts/`: the change is internal; the public API and the stored data stay the same.

### Source Code (repository root)

```text
src/crdt/sign/pending.rs                     SigningState + StatementJournal
src/crdt/sign/tests.rs                       registers pending_statement
src/crdt/sign/tests/pending_statement.rs     new: journal unit tests
src/db/connection_context.rs                 begin/end/undo_statement_signing
src/database/write.rs                        run(): journal for ordinary statements
src/database/tests/mod.rs                    registers failed_statement_signing
src/database/tests/failed_statement_signing.rs   new: store-level failure tests
tests/statement_cost.rs                      new: ignored cost test (SC-001)
Cargo.toml                                   [[test]] statement_cost, required-features test-support
CHANGELOG.md                                 written by release-plz, not by hand
```

**Structure Decision**: single library crate. Each change stays in the module that already owns the pending state.

## Complexity Tracking

No violation to justify.
