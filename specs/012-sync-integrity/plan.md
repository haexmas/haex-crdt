# Implementation Plan: Preserve data during sync

Branch `012-sync-integrity` · [Spec](spec.md) · 2026-12-21

## Summary

Decide merge identity before clearing ordinary unique claims. Defer ambiguous reassignments.
Resolve disjoint crossed claims on the same pair in the apply transaction. Keep the loser's
complete reference values. Combine partial held replays and validate supported primary keys.

## Technical context and structure

Rust 2021 library, rusqlite 0.40, SQLCipher, serde_json and uhlc. No new dependencies or
wire format. Production changes live in src/crdt/{apply,hold,trigger}. Tests exercise
Database in src/database/tests and setup in src/crdt/trigger/tests. Keep extra collision
queries on the constraint path and replay work proportional to the group.

## Constitution check

Before design, the fixes fit the existing crate, worktree and test harness. After design,
no new public operation, migration table or dependency is required. Two setup restrictions
require a breaking change notice. Run formatting, all-feature tests and lint before delivery.

## Reuse

### Reused as it is

- src/crdt/hold/store.rs:111 loads the persisted payload and scope.
- src/crdt/apply/unique.rs:188 reads the key SQLite stored.
- src/database/tests/held_support.rs:1 supplies real databases with growing schemas.

### Extended

- src/crdt/apply/unique.rs:75 and phase.rs:147 order collisions and sign displaced
  claims for apply and retries. merge.rs:46 and merge/round.rs:102 keep reference keys.
- src/crdt/hold/classify.rs:97 and budget.rs:59 retain and charge missing changes.
  src/crdt/apply/engine.rs:159 verifies retained changes on each replay.
- src/crdt/trigger/key_rules.rs:16 checks keys for both open and migration.

### New

Setup diagnostics in src/crdt/trigger/mod.rs distinguish collation and empty payload
from missing or nullable keys. Regression cases cover combinations absent from prior tests.

## Review

US1 covers FR-001–003, US2 covers FR-004, US3 covers FR-005–007, release notes cover
FR-008. The tests must include both delivery directions, idempotence, verification, budget
and explicit refetch. See [decisions](research.md), [model](data-model.md),
[contract](contracts/api.md) and [verification](quickstart.md).
