# Quickstart: validating UNIQUE resolution

Run from the worktree root, in the dev shell (`nix develop`).

```sh
cargo test --features raw-connection unique_conflict
cargo test --features raw-connection held
cargo test --features raw-connection
cargo test
PROPTEST_CASES=1000 cargo test --release --features test-support --test sync_model
cargo clippy --lib --tests --features raw-connection -- -D warnings
cargo clippy --lib --tests -- -D warnings
RUSTDOCFLAGS=-D\ warnings cargo doc --no-deps
python3 .code-checks/check.py
```

## Scenarios and where they are checked

| Scenario | Expected outcome | Spec |
|---|---|---|
| A sets `x.slug = s`, then B sets `y.slug = s`; stores exchange three rounds | both hold `x.slug = NULL`, `y.slug = s`, nothing held; B's report has `unique_cleared = 1` | US1, US1-1, FR-006 |
| A receives B's newer claim before B's clear | A holds the group, keeps `x.slug = s`; the clear releases it in the same call | US1-2, US1-3 |
| Third store C receives the claims and the clear in either order | C equals A and B, holds nothing | US1-4, FR-007 |
| Collision on two `UNIQUE` indexes of one table | each index cleared, `unique_cleared = 2` | US1-5 |
| B moves `mail` from `x` to `y` in two transactions; A receives the second first | A holds, then ends with `x = old`, `y = mail`; `unique_cleared = 0` on every store | US2, SC-002 |
| Collision on `slug TEXT NOT NULL UNIQUE` | each store keeps its claim, one group held with reason `Constraint(Unique)` | US3, SC-003 |
| Existing held-constraint tests | pass unchanged | SC-003 |
| Sync model with `notes.slug TEXT UNIQUE`, 1,000 cases | all four properties pass, nothing held | SC-001 |
