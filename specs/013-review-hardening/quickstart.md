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
