# Quickstart: checking spec 009

## Behaviour (every run)

```sh
cargo test --all-features
```

The tests of this spec are part of the suite: reuse within a transaction and its invalidation by schema changes, one
HLC per transaction, signatures equal to the signer's signature of each preimage (SC-003), and the parallel default of
`sign_columns`, including its order and error.

## Cost (by hand, release mode)

```sh
cargo test --release --features test-support --test write_cost -- --ignored --nocapture
```

It prints the time of the spec's workload (2000 records in one transaction) with the free signer and with a signer of
about 13 µs per column, and the time of 2000 one-row transactions. Compare with the numbers in
[research.md](research.md):

- SC-001: free signer ≤ 0.45 s (0.6.5: 0.70 s).
- SC-002: costly signer ≤ half of the 0.6.5 time on the same machine.
- SC-005: the one-row transactions are not slower than with 0.6.5.

`v0.6.5` has no `tests/write_cost.rs`. For the baseline, check out `v0.6.5` in a worktree of its own, copy
`tests/write_cost.rs` into it, add this entry to its `Cargo.toml` and run the same command there; the test uses only
the public API of 0.6, so it needs no change. The baseline in research.md was measured that way.

```toml
[[test]]
name = "write_cost"
path = "tests/write_cost.rs"
required-features = ["test-support"]
```

The cost checks of specs 003 and 006 still pass:

```sh
cargo test --release --features test-support --test sign_cost --test statement_cost -- --ignored --nocapture
```

## haex-vault (SC-006)

Pin the new tag in haex-vault and run its first contacts run test back to back with the tag before 0.6, in a debug
build, on one machine: `two_thousand_contacts_sync_in_time_both_ways`.
