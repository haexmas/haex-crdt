# Implementation Plan: Sign again the values a store's provider rejects

**Branch**: `010-resign-rejected-values` | **Spec**: [spec.md](spec.md)

## Summary

One new method, `Database::resign_rejected_once(key)`, built from the pieces of the upgrade pass: the batch loop of
`sign_existing_values` with a cursor per table, `sign_batch` with a new `Values::Rejected` mode that keeps the columns
whose stored signature the provider answers `Invalid`, and the resend queue of `sign_rows`.

## Design

- **Where.** `src/database/sign_upgrade/mod.rs` gets `pub(crate) fn resign_rejected(conn, hlc, provider, key)`, and
  `Database` a public method in `src/database/mod.rs` that locks the connection and calls it.
- **Mode.** `Values::Rejected` reads the rows like `Values::Unverified` (a value without an own HLC gets its row's) and
  retains a column only if it has a stored signature and `verify_column` answers `Invalid`. `UnknownSigner` and
  `Valid` are not retained, and a column without a signature is not either: signing the unsigned is the upgrade pass.
- **Record.** The configuration keys are `signatures_resigned:<key>` (`complete`) and the per-table cursor
  `signatures_resigned_table:<key>:<table>`, removed when the pass completes. The loop is the one of the upgrade pass; it
  moves into `sign_tables(conn, hlc, provider, values, cursor_prefix)` that both passes call.
- **No change to `DatabaseConfig`**, so no consumer has to touch its struct literal.

## Testing

`src/database/tests/resign_rejected.rs`, with the fixtures of `sign_upgrade.rs`: values of three origins, then raw SQL
sets the signature of some to a value the test signer rejects.

## Complexity Tracking

None.
