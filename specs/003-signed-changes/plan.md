# Implementation Plan: Signed changes

**Branch**: `003-signed-changes` | **Date**: 2026-12-08 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/003-signed-changes/spec.md`

## Summary

Every column a store stamps gets a signature in the same transaction:

- **Crate-managed transactions:** the triggers mark stamped columns as
  pending, and the crate signs them together before `COMMIT`.
- **Raw-connection statements:** the trigger signs at once.
- **Safety net:** a commit hook refuses any commit with unsigned columns
  pending.

Remote changes are checked one by one, a missing signature counting as
invalid. The classification pass of 0.6 then:

- refuses a group with an invalid change, reports it as a security event,
  and lets progress pass it;
- holds a group from an unknown signer until it is retried.

On the first open, an upgrade pass signs every stored value and held group
under its existing HLC, and queues every value for resend.

A row kept against an older delete is no longer restamped. Its lost columns
go into a resend queue and ship unchanged under a delivery stamp of the
resending store. The receiving store accepts older columns of a row that
came back. A resend carries the row's newer columns too, so it brings the
row back by itself in any order (research R10).

The no-op provider is only available to tests.

Decisions are in [research.md](research.md), storage in
[data-model.md](data-model.md), and the API in
[contracts/api.md](contracts/api.md).

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher, functions,
hooks, preupdate_hook), uhlc 0.9, serde/serde_json, uuid, sha2 (test
signer). No new dependency.

**Storage**: the store's own SQLite file, with:
- one new crate-owned `_no_sync` table (resend queue, migration `0005`);
- the existing per-table signature column;
- upgrade progress in the crate config table.

**Testing**: `cargo test` on both feature sets (default, `raw-connection`):
- unit tests in separate files beside the modules;
- integration tests in `tests/`;
- the random sync model and the convergence test of 0.6, run with a
  deterministic test signer.

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`, published on crates.io)

**Performance Goals**: SC-005. On a bulk write, the crate's own overhead
for signing is at most 70% (revised from 5% after measurement, see
`cost.md`), not counting the provider's cryptography.

**Constraints**:
- No unsigned value is ever committed (FR-001).
- Refusing one group never refuses the batch (FR-007).
- No change gets an HLC that no write created (SC-003).
- Source files stay under 500 lines; tests go in separate files.
- No logging dependency: results go through return values.

**Scale/Scope**: the upgrade pass signs a whole store once, tested at
100,000 values.

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

`.specify/memory/constitution.md` is the unfilled template; the governing
text is the spaex constitution (`.spaex/constitution.md`).

| Rule | Status |
|---|---|
| Work in a repository-local worktree on a topic branch, PR to `main` | Pass: `.worktrees/003-signed-changes`, branch `003-signed-changes` |
| Conventional Commits; breaking changes with `!` and `BREAKING CHANGE:` | Pass: R12 lists what breaks; commits planned as `feat(...)!:` |
| No squash merge | Pass |
| Files over 500 lines split | Pass: new code goes in new modules (Project Structure). `scanner/mod.rs` (462) gives up pagination to `scanner/paginate.rs` before it gains delivery ordering |
| Tests in separate files | Pass |
| No agent attribution, no secrets, no local absolute paths | Pass |
| Spec Kit gates | Pass: the spec was clarified with the operator; two corrections from research (FR-010, FR-015) are marked in the spec and reported for review |

Re-check after Phase 1: no change.

## Reuse

**Reused as it is**

- **Signed data:** `column_sig_preimage_from_parts` / `column_sig_preimage`
  (`src/crdt/apply/preimage.rs`). It is the one definition of what is
  signed, for local signing, the upgrade and verification.
- **Older format check:** `legacy_column_sig_preimage`
  (`src/crdt/apply/preflight.rs:166`).
- **Retry:** `Database::retry_held` (`src/database/held.rs`). The consumer
  calls it once its provider knows new signers (FR-009).
- **Hold machinery of 0.6:** the hold store, budget and progress floors
  (`src/crdt/hold/store.rs`, `budget.rs`, `settle.rs:97`).
- **Connection state:** `ConnectionContext` behind the commit, rollback and
  preupdate hooks (`src/db/connection_context.rs`).
- **Dirty marking:** `mark_dirty` (`src/database/install.rs:319`).

**Extended**

- **Signature JSON per row:** `build_column_sigs_json`
  (`src/database/install.rs:293`).
  - Drawn out into a shared helper that signs columns and builds the JSON.
  - An empty signature becomes an error.
  - Callers: the install backfill, the pre-commit signing step, the upgrade
    pass.
- **Hooks:** `install_tx_hlc_hooks` (`src/db/core/init.rs:150`).
  - The commit hook vetoes a commit with pending signatures.
  - The rollback hook clears them.
  - Callers: every connection.
- **SQL functions:** the `register_current_hlc_udf` pattern
  (`src/db/core/init.rs:114`).
  - Adds `haex_sign_column`.
  - Callers: `init_connection` and test connections.
- **Trigger SQL:** `generate_insert_trigger_sql` /
  `generate_update_trigger_sql` / the delete-log insert
  (`src/crdt/trigger/sql.rs`).
  - Each stamped column also replaces its signature through
    `haex_sign_column`.
  - The trigger version goes to 7.
  - Callers: install, `database/schema.rs`, the migration trigger refresh.
- **Crate write paths:**
  - `Database::write` (`src/database/write.rs:272`);
  - `write_guarded*` (`src/database/guard.rs:135`);
  - the migration engine (`src/db/migrations/engine.rs:217`);
  - `stamp_unstamped_rows` (`src/database/stamp.rs`).

  Each sets deferred mode and runs the pre-commit signing step before
  `COMMIT`.
- **Row key encoding:** the canonical PK JSON in
  `src/crdt/scanner/emit.rs`.
  - Drawn out into a shared function.
  - Used by the scanner, `haex_sign_column` and resend emission.
- **Provider:** `SignatureProvider` (`src/signature.rs`).
  - `verify_column` returns `Verdict`.
  - `sign_columns` is added.
  - Callers: `SignatureApplyPolicy`, tests, consumers (breaking).
- **Policy:** `ApplyPolicy` (`src/crdt/apply/policy.rs`).
  - `verdicts` is added; its default refuses everything.
  - Callers: the engine and custom policies.
- **Signature check:** `verify_all_signatures`
  (`src/crdt/apply/preflight.rs:156`).
  - A missing signature is invalid.
  - Returns verdicts instead of refusing the batch.
  - Callers: `SignatureApplyPolicy`.
- **Group classification:** `classify` / `gather`
  (`src/crdt/hold/classify.rs`).
  - Verdict check first.
  - Origin and HLC taken from the delivery HLC.
  - Callers: the engine and retry.
- **Hold and refusal reasons:** `HeldReason`, `Refused`
  (`src/crdt/hold/mod.rs:120`, `:206`).
  - New variants and `RefusalReason`.
  - Callers: `to_columns` and parse, settle, reports.
- **Refusal accounting:** `settle` (`src/crdt/hold/settle.rs:89`).
  - Signature refusals set no floor.
  - Callers: the engine.
- **Reports:** `ApplyReport` (`src/crdt/apply/report.rs`).
  - Adds `refused_signature`.
  - Callers: consumers.
- **Change format:** `ColumnChange` (`src/crdt/scanner/mod.rs:67`).
  - Adds `delivered_at` and `delivery_hlc()`.
  - Callers: every constructor (breaking).
- **Scanner:** `emit.rs`, `scan_table_for_local_changes`.
  - Checks signature presence (FR-004).
  - Cursor and origin filter go by delivery HLC.
  - Emits resend entries.
  - Callers: `Database` scan calls.
- **Pagination:** `paginate_changes` (`src/crdt/scanner/mod.rs:387`).
  - Moves to `scanner/paginate.rs`.
  - Keeps one delivery together.
  - Callers: consumers, tests.
- **Progress:** `progress::advance` (`src/crdt/progress.rs:66`).
  - Origin from the delivery HLC.
  - Callers: `settle`.
- **Delete shadowing:** `load_delete_shadow_map`,
  `insert_suppressed_by_deletes`, `delete_shadows_insert`
  (`src/crdt/apply/delete_propagation.rs:62-121`).
  - A row being brought back is exempt.
  - Callers: the apply phases, `attempt.rs`.
- **Delete fan-out:** `propagate_deleted_rows_to_target_tables`
  (`src/crdt/apply/delete_propagation.rs:229`).
  - Queues resends instead of calling `restamp_row`.
  - Callers: `attempt.rs`.
- **Retention cleanup:** `cleanup_deleted_rows` (`src/crdt/cleanup/mod.rs`).
  - Also prunes the resend queue.
  - Callers: consumers.
- **No-op provider:** `NoopSignatureProvider` (`src/signature.rs`).
  - Only under `cfg(any(test, feature = "test-support"))`.
  - Callers: crate tests, consumer test builds.

**New**

- **Pending signatures**, `src/crdt/sign/pending.rs`: the per-transaction
  set of columns awaiting a signature. `ConnectionContext` collects only
  table names, which is not enough.
- **Pre-commit signing**, `src/crdt/sign/commit.rs`: reads the pending
  columns' values, signs them in bulk and writes the signatures. The install
  backfill is a pattern only, since it signs rows it stamps itself.
- **`haex_sign_column`**, `src/crdt/sign/udf.rs`: the SQL function with its
  deferred and immediate modes.
- **Resend queue**, `src/crdt/resend/mod.rs` and `store.rs`, plus migration
  `src/db/migrations/sql/0005_resend.sql`. Looked at: the dirty table,
  which holds only table names, and the held-groups table, which holds only
  inbound groups.
- **Upgrade pass**, `src/database/sign_upgrade.rs`. Looked at:
  `stamp_unstamped_rows`, which changes HLCs, and the install backfill,
  which issues new HLCs. Both are patterns only.
- **Test signer**, `src/signature/test_signer.rs` under
  `cfg(any(test, feature = "test-support"))`: deterministic, and can answer
  `UnknownSigner` and `Invalid`.
- **Cost test**, `tests/sign_cost.rs`, `#[ignore]` (R13).

## Project Structure

### Documentation (this feature)

```text
specs/003-signed-changes/
├── spec.md
├── plan.md              # this file
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/api.md
├── checklists/requirements.md
└── tasks.md             # /speckit-tasks
```

### Source Code (repository root)

```text
src/
├── signature.rs                 # Verdict, sign_columns, verify_column → Verdict; Noop behind cfg
├── signature/test_signer.rs     # new, cfg(test | test-support)
├── crdt/
│   ├── sign/                    # new: pending.rs, commit.rs, udf.rs, mod.rs, tests/
│   ├── resend/                  # new: mod.rs, store.rs, tests/
│   ├── trigger/sql.rs           # signature per stamped column
│   ├── scanner/
│   │   ├── emit.rs              # presence check, resend emission, delivery HLC
│   │   ├── row_key.rs           # new: canonical PK JSON, shared
│   │   ├── paginate.rs          # new: moved from mod.rs, delivery-ordered
│   │   └── mod.rs               # ColumnChange.delivered_at
│   ├── apply/
│   │   ├── preflight.rs         # verdicts per change
│   │   ├── policy.rs            # ApplyPolicy::verdicts
│   │   ├── signature_policy.rs  # verdicts through the provider
│   │   ├── delete_propagation.rs# resend instead of restamp, shadow exemption
│   │   ├── resurrect.rs         # restamp removed; keep/resend decision only
│   │   └── report.rs            # refused_signature
│   ├── hold/{classify,settle,mod}.rs  # verdict classes, RefusalReason, reasons
│   ├── progress.rs              # delivery origin
│   └── cleanup/mod.rs           # prune resend queue
├── db/
│   ├── core/init.rs             # haex_sign_column registration, commit veto
│   ├── connection_context.rs    # deferred mode, pending set
│   └── migrations/sql/0005_resend.sql
└── database/
    ├── write.rs, guard.rs, stamp.rs, install.rs  # pre-commit signing
    ├── sign_upgrade.rs          # new: upgrade pass
    └── mod.rs                   # open runs the upgrade
tests/
├── signed_changes.rs            # new: end-to-end US1–US4
├── sign_cost.rs                 # new, #[ignore]
├── sync_model/                  # runs with the test signer
└── held_changes_convergence.rs  # runs with the test signer
```

**Structure Decision**: single library crate. Signing gets its own module
(`crdt/sign`), and so does the resend queue (`crdt/resend`). The upgrade
lives beside the other open steps in `database/`.

## Order of work

1. **Shared code, behaviour unchanged:** row key encoding, the signature
   JSON helper, pagination move.
2. **Provider and policy API:** `Verdict`, `sign_columns`, `verdicts`, the
   test signer, the no-op provider behind `cfg`. Every existing test moves
   to the test signer.
3. **Local signing:** pending set, `haex_sign_column`, triggers v7,
   pre-commit step on every crate write path, commit veto, scanner presence
   check.
4. **Verification per group:** verdicts in classification, refusal and hold
   reasons, settle without a floor for signature refusals, reports.
5. **Delivery stamp:** `ColumnChange.delivered_at`, scanner cursor and
   origin filter, pagination, classification origin, progress.
6. **Resend:** queue, fan-out queues instead of restamping, scanner
   emission, shadow exemption, cleanup. The restamp
   goes (it requires #85 merged, or this branch rebased on it).
7. **Upgrade pass:** signing, resend queueing, resumable record.
8. **Model and convergence tests, cost test, README and upgrade notes.**

## Complexity Tracking

No constitution violations to justify.
