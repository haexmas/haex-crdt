# Quickstart: check the served progress

## Automated

```sh
nix develop --command cargo test served_progress
nix develop --command cargo test --all-features
```

Expected: the tests in `src/database/tests/served_progress.rs` pass, among them the three-store test, in which a
receiver that pulls from a store holding a group and then from the group's origin ends with every group. The rest of
the suite passes unchanged (SC-004).

## In haex-vault

1. Pin the release.
2. `Replica::served` returns `served_progress()`; the serve tests of #1360 pass with the crate's holds in place of
   parked groups (SC-003).
