# Tasks for sync integrity

## Setup

- [X] T001 Check Cargo.toml, existing tests and the release baseline in CHANGELOG.md

## Foundation

- [X] T002 Trace apply, replay and setup in src/crdt and document contracts in contracts/api.md

## US1 (P1) Preserve records and displaced values

Independent check: exchange the same records in either order and compare claims and conflicts.

- [X] T003 [P] [US1] Cover transfer, mixed and crossed claims in src/database/tests
- [X] T004 [US1] Order merge decisions and defer reassignments in src/crdt/apply/unique.rs
- [X] T005 [US1] Resolve crossed claims atomically in src/crdt/apply/phase.rs and unique.rs

## US2 (P1) Preserve pending changes

Independent check: repeat a subset and release after adding the missing field.

- [X] T006 [P] [US2] Exercise partial repeats and storage limits in src/database/tests
- [X] T007 [US2] Combine and verify changes in src/crdt/hold/classify.rs and src/crdt/apply/engine.rs
- [X] T008 [US2] Charge growth and preserve prior groups in src/crdt/hold/budget.rs and settle.rs

## US3 (P1) Preserve links and stable identity

Independent check: inspect links immediately and validate new setup diagnostics.

- [X] T009 [P] [US3] Test both link directions and key errors in src/database/tests and src/crdt/trigger/tests
- [X] T010 [US3] Preserve loser values in src/crdt/apply/merge.rs and merge/round.rs
- [X] T011 [US3] Check collations and join payloads in src/crdt/trigger/key_rules.rs

## Polish

- [X] T012 Correct README.md and CHANGELOG.md and document upgrade requirements
- [X] T013 Run the verification in quickstart.md and review the diff

## PR follow-up

- [X] T014 [US1] Test denied writes and signer withdrawal in src/crdt/apply/tests/merge.rs
- [X] T015 [US1] Request a signer by operation in src/crdt/apply/policy.rs and update README.md

## Dependencies and delivery

After setup and foundation the three stories are independent. T003, T006 and T009 can run
in parallel in separate test files. Run each story's regressions before and after the
implementation. Deliver the stories together after the full suite.
