# Tasks for schema changes and resends

## Foundation

- [ ] T001 Add the crate migration and the list of dropped columns in src/crdt/dropped.rs
- [ ] T002 Assign empty delivery stamps in src/crdt/resend/store.rs

## US1 (P1) Dropped columns

- [ ] T003 [US1] Test drop, late values and re-adding on every route in src/database/tests/dropped_columns_sync.rs
- [ ] T004 [US1] Record drops from migrations and writes in src/database/schema/dropped_columns.rs, src/database/migration_commit.rs and src/database/write.rs
- [ ] T005 [US1] Discard late values in src/crdt/hold/classify.rs and src/crdt/apply/engine.rs

## US2 (P1) Updates in migrations

- [ ] T006 [US2] Test both orders, open and apply in src/database/tests/migration_update.rs
- [ ] T007 [US2] Derive the clock and queue the value in src/crdt/migration_clock.rs and src/crdt/trigger/sql.rs
- [ ] T008 [US2] Renew triggers before consumer migrations in src/db/migrations/engine.rs

## US3 (P1) Deletes and table renames

- [ ] T009 [US3] Test rename, swap and rebuild in src/database/tests/delete_table_rename.rs
- [ ] T010 [US3] Move the delete log in src/database/schema/delete_log.rs and src/crdt/trigger/misplaced.rs

## US4 (P2) Forwarding

- [ ] T011 [US4] Test a line and a ring of stores in src/database/tests/resend_forward.rs
- [ ] T012 [US4] Queue landed resends in src/crdt/apply/forward.rs

## US5 (P2) Unknown signers

- [ ] T013 [US5] Test partial deliveries in src/database/tests/held_unknown_signer.rs
- [ ] T014 [US5] Separate cells in src/crdt/hold/separate.rs, budget.rs and settle.rs

## US6 (P3) Zero

- [ ] T015 [US6] Test values, keys and the upgrade in src/database/tests/negative_zero.rs
- [ ] T016 [US6] Normalise in src/db/core/value.rs and src/crdt/apply/preimage.rs, renew in src/database/sign_upgrade/zero.rs

## Polish

- [ ] T017 Document dropped columns and migration updates in README.md
- [ ] T018 Run quickstart.md, check that each test fails without its change, review the diff

## Dependencies and delivery

T001 before US1, T002 before US2 to US4. The stories are otherwise independent. Deliver them together
after the full suite.
