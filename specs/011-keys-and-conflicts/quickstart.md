# Quickstart: validating natural keys, merge indexes and conflicts

Run everything from the repository root inside the dev shell (`nix develop` or direnv).

## Gates

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

## Scenarios

| # | Story | What to run | Expected |
|---|---|---|---|
| 1 | US1 | two stores insert the same `(note_id, tag_id)` into a join table keyed by both, with different non-key values, then exchange | one row on both, newer value |
| 2 | US5 | set up tables with: inline `UNIQUE NOT NULL`; the same as `CREATE UNIQUE INDEX x_merge`; a nullable `UNIQUE`; a partial and an expression `UNIQUE` index | first, fourth and fifth refused with `UniqueIndexUnresolvable` and the right reason; the others set up |
| 3 | US3 | spec 004's two-store slug collision | rows as in spec 004, plus one identical open conflict on both stores holding the cleared slug with its HLC and signature |
| 4 | US3 | resolve that conflict on one store, then deliver a late re-detection from a third store | closed on all three |
| 5 | US4 | collisions on two tables; read and resolve naming one | only that table's conflicts; resolving the other table's conflict fails with `ConflictOutOfScope` |
| 6 | US4 | a store that only receives a conflict | its `ApplyOutcome::conflicts` lists it |
| 7 | US2 | two stores insert contacts with the same email under `contacts_email_merge`, each with a note referring to it | one contact with the smaller key on both, both notes refer to it, `merged == 1` on the store that merged |
| 8 | US2 | after 7, a third store that edited the merged contact and added a note to it while unaware of the merge receives the survivor; then a row is created under the merged key | the third store merges itself: its newer edit and its note land on the survivor; the new row under the merged key exists on every store |
| 9 | all | sync model (`cargo test --test sync_model`) with the extended schema | 1,000 scenarios per property converge, nothing held, every displaced value in a conflict, no reference to a merged row |

The scenarios live as tests next to the code they cover (`src/database/tests/`, `tests/sync_model/`); this table is the
checklist for the review, not a script.
