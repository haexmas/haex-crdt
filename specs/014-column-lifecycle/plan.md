# Implementation Plan: Schema changes and resends never lose or block a value

Branch `014-column-lifecycle` · [Spec](spec.md) · 2026-12-25

## Summary

Compare the synced columns before and after a schema change and remember what is gone. Let the update
trigger derive a migration's clock from the previous one. Move the delete log with its table. Queue
a landed resend again. Separate cells of an unknown signer before groups are classified. Give zero
one spelling where values become JSON.

## Technical context and structure

Rust 2021 library, rusqlite, SQLCipher, sqlparser, serde_json, uhlc. No new dependency and no change
of the wire format. One crate migration adds a table; the trigger version rises.

## Constitution check

Work happens in a repository worktree, tests live in separate files, files stay below 500 lines. No
new dependency. Breaking behaviour is announced in the commits. No conflict found, before or after
the design.

## Reuse

### Reused as it is

- src/database/schema.rs `synced_table_columns`, src/database/schema/renamed_columns.rs
  `drop_column_records`, src/crdt/trigger/sql.rs `row_hlcs_json` and `row_pks_json_sql`.
- src/crdt/resend/store.rs `queue_local_write`, src/crdt/progress.rs `set_floor`,
  src/crdt/hold/store.rs `put`, `delete` and `find`.
- src/crdt/sign/commit.rs `sign_stored_columns`, src/crdt/sign/udf.rs `haex_sign_column`.

### Extended

- src/database/migration_commit.rs hooks, src/database/write.rs `CrdtTransaction`: record drops.
- src/database/schema/renamed_columns.rs `ColumnChange` gains added columns; a table rename moves
  the delete log.
- src/crdt/trigger/sql.rs update and delete triggers, src/crdt/trigger/misplaced.rs.
- src/crdt/hold/classify.rs `missing_schema`, src/crdt/apply/engine.rs `plan_row_group`,
  src/crdt/apply/report.rs `SkipReason` and `ApplyReport`.
- src/crdt/hold/budget.rs, settle.rs and `RefusalReason` for cells left out.
- src/crdt/hlc_order.rs next to `just_below`, src/db/core/value.rs and src/crdt/apply/preimage.rs.

### New

- src/crdt/dropped.rs: the list of dropped columns. The delete log and the resend queue describe
  rows, not columns.
- src/database/schema/dropped_columns.rs: what a schema change dropped. renamed_columns.rs works on
  single statements and is near the size limit.
- src/database/schema/delete_log.rs: the delete log under a new table name.
- src/crdt/migration_clock.rs: the mark of a running migration and its SQL functions. `just_below`
  is Rust only and goes the other way.
- src/crdt/hold/separate.rs: splits cells of unknown signers from a held group. classify.rs sees
  verdicts but no policy.
- src/crdt/apply/forward.rs: queues landed resends.
- src/database/sign_upgrade/zero.rs: renews signatures over a negative zero, once.

## Review

See [decisions](research.md), [model](data-model.md), [contract](contracts/api.md) and
[verification](quickstart.md).
