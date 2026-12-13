# Implementation Plan: Write statements cost what they did before signing

**Branch**: `009-write-statement-cost` | **Date**: 2026-12-13 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/009-write-statement-cost/spec.md`

## Summary

A write transaction parses, rewrites and compiles every statement anew, reads and stores its HLC at every write, signs
its columns on one core and builds the signature SQL per row. The plan keeps each of those results for the length of
the transaction:

1. A **reuse table** in `CrdtTransaction` maps a statement text to what `prepare` made of it, for `SELECT`, `INSERT`,
   `UPDATE` and `DELETE`. Any other statement and `copy_rows_verbatim` clear it.
2. The **transaction HLC** is taken once, at the first rewritten write, and the HLC slot is marked written so that the
   triggers stamp the same value for the rest of the transaction.
3. The statement runs through rusqlite's **statement cache** (`prepare_cached`), whose capacity grows to 64.
4. The default **`sign_columns`** signs 256 preimages or more on scoped threads, in order.
5. **`sign_rows`** builds its SQL once per table and column set and writes the signature patch directly.

What a transaction writes, stamps, signs and returns stays as in 0.6.5 (FR-009).

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher), sqlparser, sha2. No new dependency; threads come from
`std::thread::scope`.

**Storage**: none changed.

**Testing**: `cargo test` on both feature sets.

- Unit tests of the reuse table: `src/database/write/reuse_tests.rs`.
- Store-level tests: `src/database/tests/statement_reuse.rs` (reuse, invalidation, refusals, size limit, one HLC per
  transaction, signatures equal the signer's) and the parallel default in `src/signature/tests/sign_columns.rs`.
- Ignored cost test `tests/write_cost.rs` (SC-001, SC-002, SC-005).

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on, desktop and Android included.

**Project Type**: library (crate `haex-crdt`)

**Performance Goals**: SC-001 free signer ≤ 0.45 s; SC-002 costly signer ≤ half of 0.6.5; SC-005 no regression for
one-row transactions.

**Constraints**:

- Source files under 500 lines. `src/database/write.rs` has 496, so the reuse table goes into a new module
  `src/database/write/reuse.rs`, and `write.rs` turns into `write.rs` + `write/` (Rust module with submodule); the
  lines `prepare` gains are offset by moving `run`'s exec closures into a small helper there.
- Tests in separate files.
- No change of the public API, the wire format or the stored data. Commits are `perf(sync): …`, a patch release.

**Scale/Scope**: transactions of thousands of statements and tens of thousands of signed columns.

## Constitution Check

`.specify/memory/constitution.md` is the unfilled template; the governing text is the spaex constitution
(`.spaex/constitution.md`).

- **Reuse before new code** (ponytail, graphify-first): the graph and the code were searched (see Reuse). rusqlite's
  statement cache and the existing `prepare` steps are reused; the only new type is the reuse table, private to the
  write module.
- **Files ≤ 500 lines, tests in separate files**: yes, see Constraints.
- **No new dependency**: yes; the cost test emulates the signer's cost with `sha2` (research R6).
- **Worktree, Conventional Commits, PR, no squash**: yes.
- **No agent attribution, no secrets, no local absolute paths in committed files**: yes. The measurement table in
  research.md names versions and numbers, no paths.

No violation.

## Reuse

**Reused as it is**

- rusqlite's `Connection::prepare_cached`, already used in `src/crdt/sign/commit.rs:134` and `src/crdt/progress.rs:40`.
  The write path runs its statement through it.
- `parse_crdt_write` (`src/db/core/execute/mod.rs:59`), `CrdtTransformer::transform_execute_statement`,
  `strip_main_schema_prefix` (`src/db/core/prefix.rs:19`): unchanged, they run once per distinct statement text per
  transaction.
- `CrdtTransaction::charge` (`src/database/write.rs:326`), `run_guarded`, and the statement undo of spec 006
  (`begin/undo/end_statement_signing`): unchanged, still once per call.
- `ConnectionContext::mark_write_pending` (`src/db/connection_context.rs:124`): called once more, when the transaction
  takes its HLC.
- The pattern of `tests/statement_cost.rs` and `tests/sign_cost.rs`: an ignored release measurement with the command in
  the module docs.

**Extended**

- `CrdtTransaction::prepare` (`src/database/write.rs:243`) looks up the reuse table before parsing and stores what it
  made of a `SELECT`, `INSERT`, `UPDATE` or `DELETE`; any other statement clears the table. Caller `run` keeps its
  shape. `copy_rows_verbatim` clears the table.
- `CrdtTransaction` (`src/database/write.rs:44`) gains the reuse table and the transaction HLC (`Option<Timestamp>`).
  Its only constructor is `run_write` (`src/database/write.rs:363`).
- `transform_write` (`src/db/core/execute/mod.rs:132`) takes the transaction's HLC instead of calling
  `tx_scoped_hlc`; `tx_scoped_hlc` (`:148`) becomes the one-time step that `CrdtTransaction` calls and also marks the
  slot written. Only caller: `CrdtTransaction::prepare`.
- `query_rows` (`src/database/read.rs:122`) uses `prepare_cached`. Callers: `CrdtTransaction::query_with_columns`
  and the read path of `Database`, which gains the same reuse for repeated reads.
- The connection setup (`src/db/core/init.rs:50`) sets the statement cache capacity to 64.
- The default `SignatureProvider::sign_columns` (`src/signature.rs:135`) signs in parallel above the threshold.
  Callers `sign_rows` (`src/crdt/sign/commit.rs:76`), `sign_columns_json` (`src/crdt/sign/json.rs:38`) and the
  upgrade re-signing (`src/database/sign_upgrade/mod.rs:383`) gain it unchanged.
- `sign_rows`, `read_row`, `write_signatures` (`src/crdt/sign/commit.rs`) build the SQL once per table and column set
  and write the patch as a string. Callers `sign_pending` and `sign_stored_columns` unchanged.

**New**

- The reuse table, private, in `src/database/write/reuse.rs`. Candidates: rusqlite's statement cache (caches SQLite's
  compiled statement only, not the crate's parse and rewrite) and `SigningState` (pending columns, a different
  concern). Neither can be extended into it.
- `tests/write_cost.rs`. Candidates: `tests/statement_cost.rs` (growth within one transaction, spec 006) and
  `tests/sign_cost.rs` (a 10,000-row commit against a limit). Neither measures the mixed workload against a free and a
  costly signer.

## UI Building Blocks

design: this feature has no user-facing UI, nothing to check.

## Design

See [research.md](research.md) for the decisions and measurements, [data-model.md](data-model.md) for the in-memory
state, and [contracts/api.md](contracts/api.md) for the one documented change.

**`prepare` with reuse**:

```text
if reuse has sql:
    if entry.charges: charge(params)
    return entry
parse
if Query: store (charges = false); return sql unchanged
if not INSERT/UPDATE/DELETE: clear reuse; continue as in 0.6.5 (never stored)
as in 0.6.5: reject_primary_key_update, charge, check_alter, local-mode test,
             transform_write(statement, transaction_hlc())
store (charges = true) unless it is a schema change or a DROP
```

`transaction_hlc()` reads `current_hlc()`, aligns the `HlcService`, persists the timestamp and marks the slot written
the first time; afterwards it returns the stored value.

**`run`**: the exec closures receive the connection and the SQL as today and call `prepare_cached(sql)` instead of
`Connection::execute` / `query_row`.

**`sign_columns` default**:

```text
n = preimages.len(); cores = available_parallelism (1 on error)
if n < 256 or cores == 1: sign each in order on this thread
else: chunk size = ceil(n / cores); scope: one thread per chunk signing it in order
      join in chunk order; first Err in chunk order wins; a panic propagates as before
```

## Project Structure

### Documentation (this feature)

```text
specs/009-write-statement-cost/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/api.md
├── checklists/requirements.md
└── tasks.md            (/speckit-tasks)
```

### Source Code (repository root)

```text
src/database/write.rs                     prepare/run with reuse and the transaction HLC
src/database/write/reuse.rs               new: the reuse table
src/database/write/reuse_tests.rs         new: its unit tests
src/database/read.rs                      query_rows via prepare_cached
src/database/tests/mod.rs                 registers statement_reuse
src/database/tests/statement_reuse.rs     new: store-level tests (US1, FR-005, SC-003)
src/db/core/execute/mod.rs                transform_write takes the HLC; tx_scoped_hlc marks the slot
src/db/core/init.rs                       statement cache capacity 64
src/signature.rs                          parallel default of sign_columns, documentation
src/signature/tests/sign_columns.rs       new: order, threshold, earliest error
src/crdt/sign/commit.rs                   SQL once per table and column set, direct patch
tests/write_cost.rs                       new: ignored cost test
Cargo.toml                                [[test]] write_cost, required-features test-support
README.md                                 the parallel default, where signing is described
CHANGELOG.md                              written by release-plz, not by hand
```

**Structure Decision**: single library crate. Each change stays in the module that owns the behaviour.

## Complexity Tracking

No violation to justify.
