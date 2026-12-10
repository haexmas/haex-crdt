# Quickstart: Linear statement cost in large write transactions

## Correctness (CI)

```sh
nix develop --command cargo test
nix develop --command cargo test --all-features
```

These tests show the behaviour:

- `crdt::sign::tests::pending_statement`: a failed statement leaves the pending state equal to a clone taken before
  it. This holds for new rows, new columns of rows already pending, a cleared HLC, two failures in a row, and a success
  between two failures.
- `database::tests::failed_statement_signing`: a statement fails inside a transaction (for example a `UNIQUE`
  violation after a trigger stamped columns). The transaction continues and commits, and the stored signatures equal
  those of the same transaction without the failed statement.
- The existing tests of spec 003, unchanged (SC-003).

## Cost (by hand, release mode)

```sh
nix develop --command cargo test --release --features test-support --test statement_cost -- --ignored --nocapture
```

Expected result: the test prints the times of the first and the last 500 of 3000 rows of one transaction and passes,
because their ratio is at most 2 (SC-001). With 0.6.1 the ratio was more than 5.

```sh
nix develop --command cargo test --release --features test-support --test sign_cost -- --ignored --nocapture
```

Expected result: the cost of the bulk write is no higher than recorded in `specs/003-signed-changes/cost.md` (SC-004).

## Consumer check

In haex-vault, with the dependency pinned to tag `v0.6.2`, run
`contacts::phone::acceptance_tests::two_thousand_contacts_sync_in_time_both_ways`. The first run of 2000 contacts takes
under 60 s; it took 189 s with 0.6.1 (SC-002).

## Results (2026-12-10)

Same machine as `specs/003-signed-changes/cost.md`, release build, load average about 6.

| Measurement                                       | 0.6.1                         | With the journal |
| ------------------------------------------------- | ----------------------------- | ---------------- |
| `statement_cost`, first 500 of 3000 rows          | 192 ms                        | 66 ms            |
| `statement_cost`, last 500 of 3000 rows           | 1529 ms (ratio 8, test fails) | 64 ms (ratio 1)  |
| `statement_cost`, whole test                      | 5.3 s                         | 0.55 s           |
| `sign_cost` `bulk_write_cost`, 10,000 rows        | no run finished in 30 min     | 1.33 s fastest   |
| `sign_cost` `signing_overhead`, fastest / median  | not measured                  | +63.0% / +56.1%  |

The overhead is within the 70% that SC-005 of spec 003 allows and close to the +55% to +61% recorded there. The
figures in `cost.md` were measured on 2026-12-08, before the per-statement copy came in (f8629c7, 2026-12-09), which is
why that check did not show the regression.
