# Quickstart: validating held changes

Run from the repository root, in the dev shell (`nix develop`).

```sh
cargo test --features raw-connection held
cargo test --features raw-connection progress
cargo test --test held_changes_convergence --features raw-connection --release
cargo clippy --all-targets --features raw-connection -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
python3 .code-checks/check.py
```

## Scenarios and where they are checked

| Scenario | Expected outcome | Spec |
|---|---|---|
| Insert spread over two groups, second batch first | first apply holds the group as `IncompleteRow`; second apply releases it; the row equals the sender's | US1-1, US1-2 |
| Group for a column a later migration adds | held as `MissingColumn`; `apply_migrations` releases it; `last_retry()` reports it | US1-3, FR-009 |
| `UNIQUE` value released by a later group | held as `Constraint(Unique)`, released by the apply that brings the release | US1-4 |
| Reopen with a held group | still listed by `held_groups()`, released by the next fitting apply | US1-5 |
| Row deleted locally while its group is held | `retry_held()` lists it under `discarded` | US1-6 |
| Two origins, one hits the limit | the other's progress covers its batch; the first stops below the refused group; `begin_pull` clears the floor | US2, US4 |
| Hold policy holds a table while a flag is set | the scope's later groups wait as `AfterHeld`; clearing the flag and `retry_held()` applies them in HLC order | US3 |
| Group marked `Refetch`, column renamed locally | `begin_pull()` asks the origin from just below the group; the fresh copy replaces and releases it | US5 |
| Random history, random order and batch cuts, random migration points | both stores identical in 1,000 runs | SC-001 |
| Accounting | `applied + held + discarded + refused + every skipped_*` equals incoming plus retried changes; `released` is a subset of applied | SC-004 |
| Cost when nothing is held | at most 5% slower than 0.5 per apply call (`benches/` or a timed test against the 0.5 baseline) | SC-003 |
