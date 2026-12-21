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
