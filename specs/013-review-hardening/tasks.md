# Tasks for review hardening

## Setup

- [X] T001 Reproduce every defect with a failing test in src/**/tests

## US1 (P1) Signatures and guarded SQL

- [ ] T002 [US1] Refuse the signing function and reserved names in src/database/guard.rs and src/db/core/execute/mod.rs
- [ ] T003 [US1] Protect crate tables and trigger bodies in src/database/guard.rs
- [ ] T004 [US1] Verify the current format only in src/crdt/apply/preflight.rs and preimage.rs

## US2 (P1) Apply never stops

- [ ] T005 [US2] Resolve collisions of merge writes in src/crdt/apply/merge
- [ ] T006 [US2] Follow key moves, keep local values and validate surviving keys in src/crdt/apply/merge
- [ ] T007 [US2] Refuse generated columns in src/crdt/unique_index.rs
- [ ] T008 [US2] Preserve REAL values in Cargo.toml

## US3 (P1) Keep and ship what is held

- [ ] T009 [US3] Keep originals, requests and scope order in src/crdt/hold and src/crdt/progress.rs
- [ ] T010 [US3] Sign what a failed statement leaves in src/crdt/sign/pending.rs
- [ ] T011 [US3] Match table names and legacy clocks in src/crdt/hold/classify.rs and src/crdt/apply
- [ ] T012 [US3] Report sent values to the constraint hook in src/crdt/apply
- [ ] T013 [US3] Stamp changes of type in src/crdt/trigger/sql.rs

## US4 (P2) Schema changes

- [ ] T014 [US4] Use stored column names in src/crdt/transformer and src/crdt/insert_transformer.rs
- [ ] T015 [US4] Drop, add and rename columns with their records in src/db/migrations and src/database/schema.rs

## Polish

- [ ] T016 Complete table names in src/db/core/extract.rs, release the connection after a panic, remove dead code in src/db/lock.rs
- [ ] T017 Correct README.md, src/lib.rs and spec 003
- [ ] T018 Run quickstart.md and review the diff

## Dependencies and delivery

The stories are independent apart from src/crdt/hold/classify.rs (T009, T011) and
src/database/write.rs (T010, T014). Deliver them together after the full suite.
