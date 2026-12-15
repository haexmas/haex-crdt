# Tasks: Sign again the values a store's provider rejects

**Input**: [spec.md](spec.md), [plan.md](plan.md)

**Tests**: requested by the spec (scenarios 1 to 6, SC-001 to SC-003). Each test comes before the code that passes it.

## Phase 1: Tests

- [ ] T001 [US1] `src/database/tests/resign_rejected.rs`: rejected values are signed again with their HLC and queued
      (scenario 1, SC-001); valid and unknown-signer values and the HLCs stay (2, 3); a second call and a call after a
      reopen sign nothing, another key runs again (4, SC-002); a pass stopped after the first batch resumes (5,
      SC-003); a store with nothing rejected records the key (6); a bad key fails before it writes (FR-007)

## Phase 2: Implementation

- [ ] T002 [US1] Move the loop of `sign_existing_values` into `sign_tables` with a cursor prefix and the `Values` mode
      (`src/database/sign_upgrade/mod.rs`); no change in behaviour, the existing upgrade tests pass
- [ ] T003 [US1] Add `Values::Rejected` and `resign_rejected`; add `Database::resign_rejected_once`; make T001 pass
- [ ] T004 [US1] `cargo fmt --check`, `cargo clippy --all-targets`, `cargo test`; add the method to the README's
      consumer section and the CHANGELOG entry comes from the release PR
