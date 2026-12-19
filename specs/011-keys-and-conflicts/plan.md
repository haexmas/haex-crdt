# Implementation Plan: Natural keys, merge indexes and a conflict table

**Branch**: `011-keys-and-conflicts` | **Date**: 2026-12-19 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/011-keys-and-conflicts/spec.md`

## Summary

Lift the single-id-column key rule, so a synced table is keyed by what identifies it, references included. Replace the
two outcomes of a `UNIQUE` collision that lose data or never converge with three that need no consumer code: identity
in the key merges by LWW; a `_merge` index merges two rows into the one with the smaller key, moving references and
redirecting late changes; any other `UNIQUE` index clears the older claim as in spec 004 and records the displaced
values as a conflict in a synced, crate-owned table, read and resolved only by naming tables. Setup refuses indexes no
rule can resolve. Hiding keys from a sync server stays with the transport.

Technical approach (see [research.md](research.md)): reuse the canonical row key for addressing and as the survivor
ordering; model both new tables on `haex_deleted_rows` (synced crate table plus a post-apply fan-out); keep every moved
cell's own HLC and re-sign it locally; key conflicts by the displaced claim so detection can never reopen a resolved one.

## Technical Context

**Language/Version**: Rust, edition 2021 (crate `haex-crdt` 0.6.8)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLite), serde_json, uuid; proptest for the sync model

**Storage**: SQLite; two new crate migrations (`0007_conflicts`, `0008_merged_rows`)

**Testing**: `cargo test --all-features`; unit tests beside the code, store-level tests in `src/database/tests/`, the
property-based sync model in `tests/sync_model/`

**Target Platform**: library, consumed by haex-vault (desktop and mobile via Tauri)

**Project Type**: library

**Performance Goals**: no measurable cost on applies without collisions: index metadata is read only after a `UNIQUE`
failure, as today; merge records are loaded once per apply, like the delete shadow map

**Constraints**: every store converges whatever the delivery order (sync model); no source file over 500 lines;
last-writer-wins ordering of cells never changes because of a merge

**Scale/Scope**: touches setup (`crdt/trigger`), apply (`crdt/apply`), the database facade (`database`), crate migrations,
guard, README; about 1,500 lines with tests

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

| Rule (source) | Status |
|---|---|
| speckit-workflow-adherence (`.spaex/constitution.md`) | Pass: specify → plan → tasks → implement, review gates kept |
| graphify-first-authoring | Pass: consulted the graph and the code for every needed artifact; see Reuse below |
| ponytail: no parallel implementations, fewest files | Pass: stamping drawn out of `unique.rs` and shared, index reading shared between setup and apply; three new files where no candidate exists |
| general-coding: PR required, no direct commits to `main` | Pass: work on `011-keys-and-conflicts`, one PR per slice (research R10) |
| conventional-commit-messages, version-bump rules | Pass: breaking change marked `feat!` with a `BREAKING CHANGE:` footer (FR-017) |
| no-local-absolute-paths | Pass: all paths in these documents are repository-relative |
| Operator rule: files under 500 lines | Pass: `trigger/mod.rs` (469) and `apply/unique.rs` (425) are split before they grow |
| Operator rule: convention over config | Pass: merge behaviour chosen by the `_merge` index-name suffix, no configuration |

Re-check after Phase 1: unchanged. No violations, so Complexity Tracking stays empty.

## Reuse

**Reused as it is**

- `row_key_json`, `row_key_filter` (`src/crdt/scanner/row_key.rs:19`): canonical composite row key; also the survivor
  ordering (research R3).
- `build_pk_where_from_map` (`src/crdt/apply/grouping.rs`): composite-key `WHERE` clause.
- `discover_crdt_tables` (`src/db/init.rs:42`): makes the two new crate tables synced and triggered without new code.
- `CRATE_MIGRATIONS` (`src/db/migrations/bootstrap.rs:34`): gains `0007_conflicts` and `0008_merged_rows`.
- `sign_stored_columns` (`src/crdt/sign/commit.rs:48`), `resend::queue_local_write`,
  `HlcService::timestamp_after_and_persist`: signing, queueing and stamping of own writes.
- `paginate_changes` (`src/crdt/scanner/paginate.rs:62`): keeps the clear and its conflict in one group through their
  shared transaction HLC (FR-010).

**Extended**

- `check_primary_key` (`src/crdt/trigger/mod.rs:225`): accepts several and foreign-key columns, keeps the `NULL` check;
  `PrimaryKeyComposite` and `PrimaryKeyForeignKey` removed. Moves to `src/crdt/trigger/key_rules.rs`. Callers:
  `ensure_triggers_for_all_tables` (`src/db/init.rs:139`) and trigger setup.
- `CrdtSetupError` (`src/crdt/trigger/mod.rs:55`): gains `UniqueIndexUnresolvable`.
- `unique_indexes` / `UniqueIndex` (`src/crdt/apply/unique.rs:375`): drawn out into `src/crdt/unique_index.rs`; also
  returns partial, expression and `_merge` indexes. Callers: `unique::resolve`, the new setup check.
- `resolve` (`src/crdt/apply/unique.rs:71`): gains the merge branch and tells clear from merge. Caller:
  `src/crdt/apply/phase.rs:151`.
- `clear_and_stamp` / `stamp_cleared` (`src/crdt/apply/unique.rs:142`): the "write cells as this store's own write"
  part goes to `src/crdt/apply/local_write.rs`, shared by clear, conflict record, merge record and re-signing. Caller:
  `src/crdt/apply/phase.rs:166`.
- `ApplyOutcome` / `ApplyReport` (`src/crdt/apply/report.rs`): `conflicts` and `merged`.
- `is_crate_table` (`src/database/guard.rs:232`): both new tables.
- `propagate_deleted_rows_to_target_tables` / `load_delete_shadow_map` (`src/crdt/apply/delete_propagation.rs`): the
  pattern the merge fan-out and redirect follow; the delete log itself is unchanged, and the redirect runs before the
  delete shadow check (`src/crdt/apply/row.rs:147`).
- Sync model (`tests/sync_model/schema.rs`, `world.rs`): a composite-key join table, a `_merge` index, conflict and
  reference invariants.

**New**

- `src/crdt/apply/conflict.rs`: write a conflict with the clear; find conflicts newly open after an apply. Candidates
  looked at: the clear in `unique.rs` writes only the losing row; `crdt/hold` stores groups, not data.
- `src/crdt/apply/merge.rs`: merge, fan-out, redirect. No code merges rows today.
- `src/database/conflicts.rs`: `Database::conflicts` and `resolve_conflict`, shaped like `src/database/held.rs`.

## Project Structure

### Documentation (this feature)

```text
specs/011-keys-and-conflicts/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/api.md
└── tasks.md             # /speckit-tasks
```

### Source Code (repository root)

```text
src/
├── crdt/
│   ├── trigger/key_rules.rs        # new home of the key check + the UNIQUE setup rule
│   ├── unique_index.rs             # index description shared by setup and apply
│   └── apply/
│       ├── unique.rs               # collision dispatch: clear or merge
│       ├── local_write.rs          # stamp, sign, queue own writes
│       ├── conflict.rs             # conflict records, newly opened conflicts
│       ├── merge.rs                # merge, fan-out, redirect
│       └── report.rs               # merged, conflicts
├── database/
│   ├── conflicts.rs                # read and resolve, filtered by tables
│   └── guard.rs                    # new crate tables
├── db/migrations/sql/
│   ├── 0007_conflicts.sql
│   └── 0008_merged_rows.sql
└── table_names.rs / crdt/columns.rs  # the two table names
tests/sync_model/                   # extended schema and invariants
README.md                           # three cases, setup rule, transport note
```

**Structure Decision**: single library crate; new code goes beside the apply phase it belongs to, and the two files near
the size limit are split first.

## Complexity Tracking

None.
