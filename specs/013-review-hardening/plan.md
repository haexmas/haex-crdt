# Implementation Plan: Harden sync, signing and guarded SQL

Branch `013-review-hardening` · [Spec](spec.md) · 2026-12-24

## Summary

Fix each confirmed defect at its cause in the module that owns the rule. Start from the failing
tests. Keep every rule in one place: the guard, the merge round, the hold classification, the
transformer and the migration engine.

## Technical context and structure

Rust 2021 library, rusqlite 0.40, SQLCipher, sqlparser, serde_json and uhlc. No new dependency;
serde_json gains `float_roundtrip`. One crate migration adds a nullable column. No wire change.

## Constitution check

The work happens in a repository worktree, tests live in separate files and files stay below 500
lines. No new dependency is needed. FR-003 changes a decision of spec 003, FR-005 a setup rule;
both are breaking and announced. Questions of sync semantics stay out of scope instead of being
decided here.

## Reuse

### Reused as it is

- src/database/mod.rs `with_locked_conn` catches a panic and frees the connection.
- src/crdt/hlc_order.rs `sql_order_desc` orders clocks in SQL.
- src/crdt/hold/store.rs `mark_received` keeps a held group over a pull.
- src/database/schema/renamed_columns.rs `drop_records` removes a column's records.
- src/crdt/trigger `drop_triggers_for_table` and `setup_triggers_for_table`.

### Extended

- src/database/guard.rs `read_only_rule` and `crate_rule`, src/db/core/execute/mod.rs
  `parse_crdt_write` for reserved names and trigger bodies.
- src/crdt/apply/merge/round.rs `finish` and `last_survivor`, merge/fan_out.rs `absorb`, `take` and
  `insert_as`, merge/references.rs `point_row_at`.
- src/crdt/hold/classify.rs, settle.rs and budget.rs, src/crdt/progress.rs `begin_pull`.
- src/crdt/sign/pending.rs `undo_statement`, src/crdt/trigger/sql.rs change test.
- src/crdt/transformer/mod.rs `assigns_only_no_sync`, src/crdt/insert_transformer.rs
  `augment_do_update`: stored column names.
- src/db/migrations/engine.rs `execute_statements`, src/database/migration_commit.rs shared by open.
- src/crdt/unique_index.rs `unique_indexes`, src/db/core/extract.rs with the sqlparser visitor.

### New

Only small private helpers next to their callers, each checked against the code graph first.

## Review

US1 covers FR-001 to FR-003, US2 FR-004 to FR-006 and FR-015, US3 FR-007 to FR-012, US4 FR-013 and
FR-014. See [decisions](research.md), [model](data-model.md), [contract](contracts/api.md) and
[verification](quickstart.md).
