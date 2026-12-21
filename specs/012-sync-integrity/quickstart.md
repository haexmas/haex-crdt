# Verification

From the repository root in the Nix development shell run the following commands.

```sh
cargo test --all-features --lib
cargo test --all-features
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

Check each scenario in spec.md against the database and setup regressions. Confirm README
installation matches Cargo.toml and the merge log matches migration 0008.

## Regression coverage

| Scenario | Test module | Expected observation |
| --- | --- | --- |
| Transfer before release | database::tests::sync_integrity | Two contacts and no merge tombstone |
| Identity and slug collision | database::tests::sync_integrity | Recoverable slug indexed by the survivor |
| Crossed claims | database::tests::sync_integrity | Two winners and two recoverable losses, or neither clear on failure |
| Restricted policy | crdt::apply::tests::merge | Allow row-only clears, preserve refused values and roll back unfinished merges |
| Interrupted relay page | database::tests::held_refetch | Original field survives the schema migration |
| Larger group and retained signatures | database::tests::held_limits and signed_retry | Limit respected and retained signers checked again |
| References to primary and alternate keys | database::tests::merge_references | Both cards and both notes have a parent immediately |
| Case-insensitive key, forwarding and deletion | crdt::trigger::tests::key_rules and database::tests::held_unique_delete | Setup rejects ambiguous identity |
| Composite join | database::tests::pk_only | A key-only insert ships its default membership value |
