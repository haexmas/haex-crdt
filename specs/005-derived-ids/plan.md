# Implementation Plan: Derived row keys

**Branch**: `005-derived-ids` | **Date**: 2026-12-09 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/005-derived-ids/spec.md`

## Summary

One new module, `src/derived_id.rs`, holds `derived_id(namespace, values)`: the UUID version 5 of the namespace and the
compact JSON array of the values, each spelled by `convert_value_ref_to_json`, the crate's one spelling of a SQLite
value. `open_and_init_db` registers the SQL function `crdt_derived_id(namespace, value, ...)` beside `gen_uuid`, so it
exists on the store's connection from before the migrations on. The SQL function parses the namespace and calls the
same Rust function, so both cannot drift apart. The release is a patch, 0.6.1.

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher), serde_json, uuid 1 with the added feature `v5` (SHA-1
through `sha1_smol`, which the feature brings). No new crate in `Cargo.toml`.

**Storage**: none. The function reads nothing and writes nothing.

**Testing**: `cargo test` on both feature sets. Unit tests in `src/derived_id/tests.rs` (fixed vectors, every type,
boundaries, errors, Rust equals SQL); a store-level test in `src/database/tests/derived_id_rows.rs` (a migration fills
an id, two stores insert the same natural key concurrently and converge).

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`, published on crates.io)

**Constraints**: source files under 500 lines, tests in separate files; the spelling of a value is the crate's
existing one, never a second encoder.

## Constitution Check

`.specify/memory/constitution.md` is the unfilled template; the governing text is the spaex constitution
(`.spaex/constitution.md`).

- **Reuse before new code**: the value spelling, the UDF registration and the UUID crate exist and are reused (see
  Reuse). The only new artifact is the function itself.
- **Tests in separate files**: yes.
- **No new dependency**: one feature of an existing dependency.
- **Conventional Commits, PR, no squash**: yes.

No violation.

## Reuse

**Reused as it is**

- `convert_value_ref_to_json` (`src/db/core/value.rs:88`): spells each value, including `{"$blob_hex": ...}` for
  BLOBs and the error for a REAL JSON cannot carry.
- The UDF registration in `open_and_init_db` (`src/db/core/init.rs:89`, `gen_uuid`): the new function is registered
  the same way, on the same connection.
- `uuid::Uuid::new_v5`: the algorithm.

**Extended**

- `Cargo.toml`: `uuid` gains the feature `v5`. No caller changes.
- `src/crdt/columns.rs`: gains `DERIVED_ID_FUNCTION_NAME` beside `UUID_FUNCTION_NAME`.
- `src/lib.rs`: re-exports `derived_id`.

**New**

- `src/derived_id.rs`: `derived_id` and the SQL function's body. Candidates looked at: `row_key_json`
  (`src/crdt/scanner/row_key.rs`) spells a row key as a JSON object of column names, which a derived id must not
  depend on (a renamed column would change every id), so it is not extended; `gen_uuid` is random.

## UI Building Blocks

design: this feature has no user-facing UI, nothing to check.

## Design

**Spelling.** The name hashed is the compact JSON array of the values, `serde_json::to_vec` of
`[v1, v2, ...]`, each `vN` from `convert_value_ref_to_json`. JSON strings quote their content, so boundaries are kept;
numbers and strings differ in JSON, so `1` and `'1'` differ; a BLOB is an object, so it differs from the text of its
hex. `serde_json` writes a given value the same way on every platform.

**Rust API.** `pub fn derived_id(namespace: &Uuid, values: &[rusqlite::types::Value]) -> Result<Uuid>`. An empty slice
and an unspellable value are `Error` (a `DatabaseError::ValidationError`, as for every unspellable value).

**SQL API.** `crdt_derived_id(namespace TEXT, value, ...)` returns the id as lowercase hyphenated text, the spelling
`gen_uuid` uses. It needs at least two arguments. Flags: `SQLITE_UTF8 | SQLITE_DETERMINISTIC | SQLITE_INNOCUOUS`. A
namespace that is not text in UUID form, a missing value and an unspellable value are SQL errors.

**Where it is registered.** `open_and_init_db` only: every connection the crate opens goes through it, and it runs
before the migrations.

**Re-signing a rebuilt table (FR-008).** `sign_renamed_tables` (`src/database/sign_upgrade/mod.rs`) already signs a
table whose triggers a rename carried along. It now also takes every synced table that carries no CRDT trigger at
all, which is a table a migration created or rebuilt since the last open. For those it signs only the values whose
stored signature does not verify (`Values::Unverified`), so a rebuild that keeps table and key costs nothing and
queues nothing. The row reader of the pass (`rows.rs`) reads the stored signature map for that check.

## Project Structure

```text
src/derived_id.rs                      # new: derived_id, SQL body
src/derived_id/tests.rs                # new: unit tests
src/database/tests/derived_id_rows.rs  # new: migration and convergence
src/db/core/init.rs                    # registers crdt_derived_id
src/crdt/columns.rs                    # DERIVED_ID_FUNCTION_NAME
src/lib.rs                             # pub use derived_id
Cargo.toml                             # uuid feature v5
README.md                              # when to derive an id
src/database/sign_upgrade/{mod,rows}.rs # re-sign a rebuilt table (FR-008)
src/crdt/trigger/mod.rs                # has_no_crdt_triggers
```
