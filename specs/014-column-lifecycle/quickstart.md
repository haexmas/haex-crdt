# Verification

```sh
cargo fmt --all -- --check
python3 .code-checks/check.py
cargo clippy --lib --tests --features test-support -- -D warnings
cargo clippy --lib --tests --features raw-connection,test-support -- -D warnings
cargo test --lib --tests --features test-support
cargo test --lib --tests --features raw-connection,test-support
cargo test --doc
cargo test --doc --features raw-connection
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --features raw-connection
```

Every new regression test must fail when its fix is reverted.

The acceptance scenarios of the [specification](spec.md) are the tests `dropped_columns_sync`,
`migration_update`, `delete_table_rename`, `resend_forward`, `held_unknown_signer` and
`negative_zero` in src/database/tests.
