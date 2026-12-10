# Quickstart: Renamed columns keep their values in sync

## Correctness (CI)

```sh
nix develop --command cargo test
nix develop --command cargo test --all-features
```

The new store tests (`src/database/tests/renamed_columns.rs`) and the migration-path tests cover:

- a schema-mode rename: every row's value is listed under the new name with its old HLC, and its signature verifies;
- a failed rename and a rolled-back transaction: the records stay under the old name;
- a column written and renamed in one transaction: signed under the new name at commit;
- `a`→`b`→`c`, a swap through a temporary name, a column rename together with a table rename, a rename together with
  an added column;
- a consumer migration that renames a column, at open and through `apply_migrations`: same outcome, and the renamed
  column gets no baseline;
- two stores: one asks the other for everything after the rename and receives all values with their HLCs; two stores
  that both rename send nothing because of it.

## Consumer check

In haex-vault (spec 118), pin the release and remove the `#[ignore]` of
`a_value_written_before_a_rename_arrives_under_the_new_name` and
`a_value_held_before_a_rename_arrives_under_the_new_name_once_fetched_again`; both pass.

Result before the release (T013): with haex-vault's worktree patched locally to this branch (a one-off cargo `--config`
patch, not committed), both tests run with `--ignored` pass (2 passed, 0 failed).
