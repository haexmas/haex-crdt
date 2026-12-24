---

description: "Task list for signed changes"
---

# Tasks: Signed changes

**Input**: Design documents from `specs/003-signed-changes/`

**Prerequisites**: [plan.md](plan.md), [spec.md](spec.md), [research.md](research.md), [data-model.md](data-model.md), [contracts/api.md](contracts/api.md), [quickstart.md](quickstart.md)

**Tests**: requested.
- Every acceptance scenario of the spec is a test, written before the code
  it checks and seen failing first.
- Tests live in separate files (constitution).
- Every source file stays below 500 lines.

**Organization**:
- **Phase 2** carries the plan's Extended entries that change no behaviour
  yet, with their callers.
- **Phase 5** builds the delivery stamp, which User Stories 3 and 4 both
  need. Running US1 and US2 first means every story after them works with
  real signatures.

**Every task** ends with `cargo build --all-targets` passing on both feature
sets. A phase ends with its tests and the whole suite green.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an open task)
- **[Story]**: US1 to US5 as in spec.md

---

## Phase 1: Setup

- [X] T001 Bring the branch up to date with `main` including #85 (`eb2ee7e`).
  - The operator chooses rebase or merge; an earlier rebase was blocked
    pending permission.
  - Check: `src/crdt/apply/resurrect.rs` holds `columns_to_restamp`, and
    `src/signature.rs` has no `resign_column`.
- [X] T002 Measure the baseline for SC-005 before any code change.
  - Add `tests/sign_cost.rs`: an `#[ignore]` test, `raw-connection`, with a
    `[[test]]` entry in `Cargo.toml`.
  - It opens a store with one synced table of 10 TEXT columns, writes
    10,000 rows in one `Database::write`, and prints the median of 15 runs
    on fresh stores.
  - Run it in release mode and write the figure, the machine and the
    command into `specs/003-signed-changes/cost.md`.

---

## Phase 2: Foundational (blocking)

**Purpose**: the shared code, the new API types and the storage every story
builds on. No change in behaviour yet.

- [X] T003 [P] Draw the canonical primary-key JSON of
  `src/crdt/scanner/emit.rs` (lines ~27-58) out into
  `pub(crate) fn canonical_row_key(pk_columns, values) -> Result<String>` in
  a new `src/crdt/scanner/row_key.rs`, and have `emit.rs` call it.
  - Tests in `src/crdt/scanner/tests/row_key.rs`:
    - TEXT, INTEGER, REAL and BLOB keys;
    - a composite key in declaration order;
    - equality with what the scanner emitted before.
- [X] T004 [P] Move `paginate_changes`, `Paginable` and `group_bytes` from
  `src/crdt/scanner/mod.rs` (line ~387) to a new
  `src/crdt/scanner/paginate.rs`, unchanged.
  - Keep the re-exports.
  - Existing tests stay green.
- [X] T005 [P] Draw `build_column_sigs_json`
  (`src/database/install.rs:293`) out into a new `src/crdt/sign/json.rs`:
  - `pub(crate) fn sign_columns_json(provider, table, row_key, columns: &[(name, hlc, value)]) -> Result<Map>`;
  - it calls `SignatureProvider::sign_columns` once, encodes each signature
    as lowercase hex, and still skips empty signatures (T023 makes them an
    error);
  - create `src/crdt/sign/mod.rs`, declare it in `src/crdt/mod.rs`, and
    make the install backfill call it;
  - backfill tests stay green.
- [X] T006 Provider API in `src/signature.rs`, per
  [contracts/api.md](contracts/api.md):
  - add `pub enum Verdict { Valid, UnknownSigner, Invalid }` (`Copy`, `Eq`,
    exported from `src/lib.rs`);
  - `verify_column` returns `Verdict`;
  - add `sign_columns` with a default that loops over `sign_column`;
  - `verify_all_signatures` (`src/crdt/apply/preflight.rs:156`) maps
    anything but `Valid` to the existing batch error for now.

  Callers: every test provider in `src/crdt/apply/tests/sig.rs`,
  `src/crdt/apply/preflight/tests.rs`, `src/database/tests/mod.rs`
  (`EchoSignatureProvider`) and `src/signature/tests.rs`.
- [X] T007 Test signer and the no-op provider behind a feature (R11):
  - add feature `test-support = []` in `Cargo.toml`;
  - move `NoopSignatureProvider` behind
    `#[cfg(any(test, feature = "test-support"))]`;
  - add `src/signature/test_signer.rs` (same `cfg`, exported):
    - `TestSigner::new(key: &str)`;
    - signs as hex of SHA-256(key ‖ preimage);
    - verifies against the keys in a shared set;
    - `learn(key)` and `revoke(key)` change the answers between `Valid`,
      `UnknownSigner` and `Invalid`;
  - integration tests in `tests/` need the feature: add
    `required-features` (`test-support`) to their `[[test]]` entries;
  - CI (`.github/workflows/ci.yml`) and quickstart run
    `--features raw-connection,test-support`.

  Tests in `src/signature/tests/test_signer.rs`.
- [X] T008 [P] Add `fn verdicts(&mut self, changes: &RemoteChanges) -> Result<Vec<Verdict>>`
  to `ApplyPolicy` in `src/crdt/apply/policy.rs`.
  - The default is `Invalid` for every change.
  - `SignatureApplyPolicy` (`src/crdt/apply/signature_policy.rs`)
    implements it through the provider, `Invalid` for a change without
    `sig`.
  - Not yet called by the engine.
  - Unit test in `src/crdt/apply/tests/policy/verdicts.rs`.
- [X] T009 Add `pub delivered_at: Option<String>` to `ColumnChange` in
  `src/crdt/scanner/mod.rs`:
  - `#[serde(default, skip_serializing_if = "Option::is_none")]`;
  - add `pub fn delivery_hlc(&self) -> &str`;
  - set `delivered_at: None` in every struct literal in `src/`, `tests/`
    and doc comments (about 34 places);
  - a serde round-trip test shows a change without the field serializes as
    in 0.6.
- [X] T010 [P] Resend queue storage:
  - add `TABLE_RESEND = "haex_crdt_resend_no_sync"` to
    `src/table_names.rs` and export it;
  - write `src/db/migrations/sql/0005_resend.sql` per
    [data-model.md](data-model.md): primary key
    `(table_name, row_pks, column_name)`, index
    `(table_name, delivered_at)`;
  - append it to the crate migrations (`src/db/migrations/bootstrap.rs`);
  - add the table to `is_crate_table` (`src/database/guard.rs`).

  Test in `src/db/migrations/tests/resend_table.rs`: a fresh store and a
  0.6 store have the table after open, with no triggers.
- [X] T011 [P] Reasons and report:
  - in `src/crdt/hold/mod.rs`:
    - `HeldReason::UnknownSigner` and
      `HeldReason::AwaitingNewerWrite { table }`, with storage forms
      `unknown_signer` and `awaiting_newer_write`;
    - `pub enum RefusalReason { Limit, Signature { change: Option<usize> } }`;
    - `Refused.reason`, where the existing refusals set `Limit`;
  - `ApplyReport.refused_signature` in `src/crdt/apply/report.rs`.

  Round-trip test in `src/crdt/hold/tests/reason.rs`.

**Checkpoint**: everything builds, and the whole suite passes with
unchanged expectations.

---

## Phase 3: User Story 1 - every value a store ships is signed when it is written (P1) 🎯 MVP

**Goal**: every local write signs each stamped column before its
transaction commits; nothing unsigned is ever committed or shipped.

**Independent test**: T012 to T015.

- [X] T012 [P] [US1] `src/database/tests/signed_writes.rs`, with the test
  signer. Write through:
  - `Database::write`: insert, update, upsert setting a column to its
    current value, delete;
  - `write_guarded_with` in normal and schema mode;
  - a migration that inserts rows after the HLC exists;
  - an autocommit statement on `with_connection` (`raw-connection`);
  - the stamp pass on open.

  Scan every table, delete log included. Every change verifies with the
  signer over its HLC and value (US1-1 to US1-4, FR-001, FR-002, SC-001),
  and an update leaves the other columns' signatures unchanged (US1-2).
- [X] T013 [P] [US1] `src/database/tests/signed_write_errors.rs`:
  - a provider whose `sign_columns` fails makes the write return the error
    and leaves the row and the dirty table untouched (US1-5, FR-003);
  - the same for an autocommit statement on a raw connection;
  - a provider returning an empty signature fails the write.
- [X] T014 [P] [US1] `src/crdt/sign/tests/veto.rs`: a transaction that
  leaves a pending column unsigned is refused at commit and leaves nothing
  behind (FR-001 safety net). The test calls the pending set directly.
- [X] T015 [P] [US1] `src/crdt/scanner/tests/unsigned.rs`: a row whose
  column has an HLC entry but no signature (written with triggers off)
  makes the scan return `DatabaseError::UnsignedColumn { table, row_pks, column }`
  (FR-004).
- [X] T016 [US1] Pending set and modes, in a new
  `src/crdt/sign/pending.rs`:
  - a set of `(table, row_key, column)` per transaction;
  - `ConnectionContext` (`src/db/connection_context.rs`) holds it, with a
    `deferred` flag the crate sets on the transactions it opens;
  - `install_tx_hlc_hooks` (`src/db/core/init.rs:150`) clears both on
    rollback and vetoes the commit (returns `true`) while the set is not
    empty.

  Unit tests in `src/crdt/sign/tests/pending.rs`.
- [X] T017 [US1] `haex_sign_column(table, column, hlc, value, pk1, …)` in a
  new `src/crdt/sign/udf.rs`, registered in `init_connection` beside
  `current_hlc` (pass the provider into connection setup; update the
  callers in `src/database/` and the test connections):
  - **deferred:** records the column as pending and returns NULL;
  - **immediate:** builds the row key with `canonical_row_key` (T003) and
    the signed data with `column_sig_preimage_from_parts`, signs, and
    returns the hex signature;
  - a provider error is a `UserFunctionError`, which aborts the statement.
- [X] T018 [US1] Triggers in `src/crdt/trigger/sql.rs`:
  - for every column the insert trigger and each update branch stamp, also
    set `haex_column_sigs_no_sync` to `json_set` of the function's result,
    or `json_remove` when it returns NULL;
  - the delete-log insert gets the same through the delete-log table's own
    insert trigger;
  - set `DEFAULT_TRIGGER_VERSION` to 7 (`src/database/config.rs:23`);
  - update `src/crdt/trigger/tests/*` for the new statements.
- [X] T019 [US1] Pre-commit signing in a new `src/crdt/sign/commit.rs`:
  - `pub(crate) fn sign_pending(tx, provider) -> Result<()>` drains the
    set;
  - per row, it reads the pending columns' values and HLCs, calls
    `sign_columns_json` (T005), and writes the merged signature map in one
    `UPDATE` of the signature column (which fires no tracked trigger);
  - no-op when the set is empty.
- [X] T020 [US1] Wire deferred mode and `sign_pending` before `COMMIT`
  into:
  - `Database::write` (`src/database/write.rs:272`);
  - `write_guarded`, `write_guarded_with` (`src/database/guard.rs:135`);
  - the migration engine (`src/db/migrations/engine.rs:217`) and
    `src/db/migrations/compat.rs:34`;
  - `stamp_unstamped_rows` (`src/database/stamp.rs`), which now signs the
    rows it stamps;
  - the install backfill (`src/database/install.rs:67`).
- [X] T021 [US1] Presence check in `src/crdt/scanner/emit.rs`: a shipped
  column without a signature entry is `DatabaseError::UnsignedColumn`
  (new variant in `src/db/error.rs`).
- [X] T022 [US1] Switch the crate's own tests from `NoopSignatureProvider`
  to `TestSigner` where they scan changes and apply them to a second
  store:
  - `src/database/tests/mod.rs` `Fixture`, `tests/end_to_end.rs`,
    `tests/convergence.rs`, `tests/sync_model/`,
    `tests/held_changes_convergence.rs`;
  - keep Noop only where a test is about the no-op provider itself.
- [X] T023 [US1] An empty signature from the provider is an error in
  `sign_columns_json` and in `haex_sign_column` (FR-003).

**Checkpoint**: T012 to T015 pass. The whole suite is green with the test
signer.

Implementation notes:

- `haex_sign_column` takes the primary key as name/value pairs
  (`…, pk_name, pk_value, …`), so the function builds the row key without
  reading the schema.
- An update trigger signs a column again when its HLC entry changed but its
  value did not: an `ON CONFLICT DO UPDATE` to the current value stamps the
  HLC itself (`InsertTransformer::augment_do_update`).
- The schema-mode baseline of an added column is signed through the same
  function; the stamp pass signs with `sign_stored_columns`.
- `compat.rs` only renames, so it needs no signing; the install backfill
  already signed.
- The apply-level tests keep the no-op provider until Phase 4 changes
  verification.
- A restamp leaves columns unsigned, which the scan now refuses. Until
  Phase 7 removes it, these tests are ignored with a note naming T045:
  - five restamp tests in `delete_conflict.rs`;
  - `a_delete_and_a_newer_concurrent_edit_converge` in
    `tests/convergence.rs`;
  - `relay_replicas_converge` and `peer_replicas_converge` in
    `tests/sync_model/main.rs`.

  Phase 7 runs right after Phase 5, ahead of Phase 6, and un-ignores
  them.

---

## Phase 4: User Story 2 - a change without a valid signature is refused, and only that change's group (P1)

**Goal**: verdicts per change; invalid groups refused and reported,
unknown-signer groups held; the rest of the batch applies.

**Independent test**: T024 to T027.

- [X] T024 [P] [US2] `src/database/tests/signed_apply.rs`: one batch with
  a valid group, a group whose change has no signature, a group with an
  altered value, and a group from a key the signer does not know.
  - Only the valid group applies (US2-1).
  - The stripped and altered groups are in `groups.refused` with
    `RefusalReason::Signature { change }` pointing at the first bad change,
    and `report.refused_signature` counts their changes (US2-2, FR-007,
    FR-008).
  - The unknown-signer group is held as `UnknownSigner` (US2-4).
  - Progress for the refused groups' origin passes them (US2-6, FR-010).
- [X] T025 [P] [US2] `src/database/tests/signed_retry.rs`:
  - `learn` the key, then `retry_held()` applies the held group (US2-5,
    FR-009);
  - `revoke` the key of a held group, then `retry_held()` refuses it as
    `Signature`;
  - a revoked key's group in a new batch is refused (US2-3).
- [X] T026 [P] [US2] `src/database/tests/signed_batch.rs`: 1,000 groups
  with 10 invalid groups spread through them; exactly 990 apply and 10 are
  reported, in one call (SC-002).
- [X] T027 [P] [US2] `src/crdt/apply/tests/policy/verdicts_default.rs`: a
  custom `ApplyPolicy` that does not implement `verdicts` refuses every
  group of a signed batch.
- [X] T028 [US2] `verify_all_signatures` (`src/crdt/apply/preflight.rs`)
  returns `Vec<Verdict>`:
  - a missing signature is `Invalid` without asking the provider;
  - no older format is accepted (spec 013, FR-003);
  - `SignatureApplyPolicy::verdicts` uses it, and its `preflight` keeps
    only `on_before_apply`.
- [X] T029 [US2] Engine (`src/crdt/apply/engine.rs`):
  - call `policy.verdicts` after the structural preflight and before the
    transaction opens;
  - carry each change's verdict into `gather`, as a verdict per index on
    `Candidate` (`src/crdt/hold/classify.rs`);
  - a retried stored group gets fresh verdicts in `retry_all`
    (`src/crdt/hold/retry.rs`).
- [X] T030 [US2] `classify` (`src/crdt/hold/classify.rs`), as a first
  step:
  - a candidate with an `Invalid` verdict is refused through
    `Budget::refuse` with `RefusalReason::Signature`;
  - a candidate with an `UnknownSigner` verdict and no invalid one is held
    as `UnknownSigner` (through `budget.hold`);
  - a stored group that turns `Invalid` on retry is removed from the store
    and refused.
- [X] T031 [US2] `settle` (`src/crdt/hold/settle.rs:89`):
  - sets no floor for `Signature` refusals;
  - counts `refused_signature`;
  - `Limit` refusals keep their floor.
- [X] T032 [US2] Remove the batch error for signatures from the apply
  path:
  - `Error::SignatureVerificationFailed` is no longer returned; keep the
    variant if anything else uses it, else remove it and note it for
    T050;
  - update the doc of `SignatureProvider`, the trust contract in
    `src/crdt/apply/policy.rs`, and the tests in `src/crdt/apply/tests/sig.rs`
    and `src/crdt/apply/preflight/tests.rs` that expected the batch error.

**Checkpoint**: T024 to T027 pass. The whole suite is green.

Implementation notes:

- `signature_verdicts` folded into `verify_all_signatures`, which now
  returns `Vec<Verdict>`; a JSON `null` signature counts as missing.
- The engine fills `Candidate.verdicts` after `gather`: batch groups from
  the batch's verdicts, retried held groups from a fresh `policy.verdicts`.
- Signature refusals live in `Budget.refused_signature`, apart from the
  `Limit` refusals, so they set no floor and do not refuse later groups of
  their origin. A batch with a signature refusal does not advance that
  delivery origin.
- `Error::SignatureVerificationFailed` is removed (for T050).
- The apply tests' `change()` helper signs with `TestSigner::new("local")`;
  `resign()` signs an edited change again.

---

## Phase 5: Delivery stamp (shared by User Stories 3 and 4)

**Goal**: changes with `delivered_at` are delivered, paged, held, refused
and progressed by their delivery HLC; the resend queue ships through the
scanner.

**Independent test**: T033.

- [X] T033 [P] `src/crdt/resend/tests/delivery.rs`. A queued column:
  - is emitted with its stored value, HLC and signature and `delivered_at`;
  - passes a cursor below its delivery HLC and not one above it;
  - passes the origin filter of its delivering store even though its HLC
    names another origin.

  Also:
  - `paginate_changes` keeps all changes of one delivery HLC together;
  - applying it makes progress advance for the delivering store, not the
    original origin;
  - a group held from it is stored under the delivery origin and HLC.
- [X] T034 Resend store in a new `src/crdt/resend/store.rs`
  (`src/crdt/resend/mod.rs`, declared in `src/crdt/mod.rs`):
  - `queue(tx, table, row_key, column, delivered_at)`, which ignores an
    existing entry (FR-021);
  - `due(conn, table, after) -> Vec<Entry>`, ordered by delivery HLC;
  - `remove_row(tx, table, row_key)`;
  - `prune(tx, cutoff)`.
- [X] T035 Scanner (`src/crdt/scanner/emit.rs`,
  `scan_table_for_local_changes`):
  - the cursor and origin filter use `delivery_hlc()`;
  - due resend entries of the table are emitted after the row changes,
    built from the row as it is stored now;
  - a table with due entries counts as dirty for `scan_dirty_tables`.
- [X] T036 `paginate_changes` (`src/crdt/scanner/paginate.rs`) groups and
  orders by `delivery_hlc()`.
- [X] T037 Classification and progress:
  - `gather` (`src/crdt/hold/classify.rs`) groups a batch by delivery HLC
    first, then HLC;
  - takes origin and group HLC from the delivery HLC;
  - keeps the hold store's `(origin, hlc)` key on the delivery values;
  - `progress::advance` (`src/crdt/progress.rs:66`) receives delivery
    HLCs.
- [X] T038 Cleanup and deletes:
  - `cleanup_deleted_rows` (`src/crdt/cleanup/mod.rs`) prunes the queue by
    the same cutoff;
  - the delete trigger and the remote delete fan-out remove a deleted
    row's entries.

  Tests in `src/crdt/resend/tests/prune.rs`.

**Checkpoint**: T033 passes. The whole suite is green.

**Implementation notes (Phase 5)**:

- The tests that need a whole store live beside the other store tests:
  T033 in `src/database/tests/resend_delivery.rs`, T038 in
  `src/database/tests/resend_prune.rs`. The store itself is tested in
  `src/crdt/resend/tests.rs`.
- A group is keyed by its delivery HLC alone. A resend's delivery HLC is a
  fresh HLC of the resending store, so it never coincides with a write's
  HLC, and the changes inside the group keep their own HLCs for LWW.
- Queueing marks the table dirty, as a write does; `scan_dirty_tables`
  needs no second source.
- Preflight checks `delivered_at` like an HLC and refuses one without an
  origin.
- The remote delete fan-out removes a row's entries under its canonical
  key, the local delete trigger by the key it logs.

---

## Phase 6: User Story 3 - an existing store is signed once on upgrade (P1)

**Goal**: the first open with the new version signs every value and held
group under its existing HLC, queues every value for resend, resumably and
once.

**Independent test**: T039 to T042.

- [X] T039 [P] [US3] `src/database/tests/sign_upgrade.rs`. Build a "0.6"
  store:
  - values of three origins, including one applied from a peer;
  - clear the signature columns, delete the upgrade record, triggers off;
  - one held group.

  Open with the test signer. Then:
  - every value verifies, every row and HLC is identical to before, and
    every value has exactly one resend entry (US3-1, US3-2, FR-012,
    FR-015, SC-004 at 100,000 values in an `#[ignore]` variant);
  - the held group's changes verify and it stays held (US3-4, FR-013);
  - a second open signs and queues nothing (US3-5).
- [X] T040 [P] [US3] `src/database/tests/sign_upgrade_resume.rs`: a
  test-only hook makes the pass fail after the first table. The open
  returns the error and no scan is possible. The next open completes the
  rest and leaves the first table untouched (US3-3, FR-014).
- [X] T041 [P] [US3] `src/database/tests/sign_upgrade_errors.rs`: a
  provider that cannot sign makes the open fail and says why (edge case:
  key unavailable).
- [X] T042 [P] [US3] `tests/signed_mixed_versions.rs`, with two stores:
  - B is not upgraded (signatures cleared, upgrade record removed, kept
    closed); A is upgraded;
  - B's unsigned changes, applied on A, are refused as `Signature`;
  - B is then opened, which upgrades it; its resends reach A through a
    relay that pulls by per-origin progress, apply, and both stores are
    equal (US3-6, FR-015, FR-016).
- [X] T043 [US3] Upgrade pass in a new `src/database/sign_upgrade.rs`. Per
  synced table not yet recorded, in its own `IMMEDIATE` transaction:
  - read every row's columns that have an HLC;
  - sign them in bulk under that HLC;
  - write the signature maps;
  - queue every such column under one delivery HLC of this store;
  - record the table.

  Then sign the changes of every held group (`src/crdt/hold/store.rs`
  gains a call that rewrites a group's stored changes). Record completion
  and remove the per-table records.
- [X] T044 [US3] Call the pass from `Database::open`
  (`src/database/mod.rs`) after `stamp_unstamped_rows` and before the
  retry of held groups. An error fails the open.

**Checkpoint**: T039 to T042 pass. The whole suite is green.

**Implementation notes (Phase 6)**:

- Each row's resend gets a delivery HLC of its own instead of one per
  table (research R8 amended): one delivery of a whole table would be one
  group, too large to page or to hold, and refused for its hold limit.
- The pass runs right before `stamp_unstamped_rows`, not after: rows the
  stamp pass stamps are writes of this open, which ship anyway and need no
  resend. A new store finds no stamped row and queues nothing.
- The delete log is signed and queued like any synced table.
- The test hook of T040 is a thread-local `FAIL_BEFORE_TABLE` in
  `src/database/sign_upgrade.rs`; `src/crdt/hold/store.rs` gained
  `rewrite_changes`.
- SC-004 at 100,000 values (`#[ignore]` test in
  `src/database/tests/sign_upgrade.rs`): 1.35 s in release on the
  development machine.

---

## Phase 7: User Story 4 - a row kept against an older delete reaches the deleting store whole (P2)

**Goal**: no restamp; lost columns are resent unchanged; the deleting store
accepts older columns of a row that came back, and holds a resend that
overtakes the newer write.

**Independent test**: T045 to T048.

- [X] T045 [P] [US4] `src/database/tests/resend_conflict.rs`, replacing the
  restamp expectations of `src/database/tests/delete_conflict.rs`. A
  deletes, B updates one column later, and they sync through a relay that
  pulls by per-origin progress. Afterwards:
  - both stores hold the whole row;
  - A's older columns carry their original HLC and a signature that
    verifies;
  - no column on B has an HLC that no write created (US4-1, US4-2, US4-4,
    FR-017, FR-018, FR-020).

  The same must hold with NOT NULL columns.
- [X] T046 [P] [US4] `src/database/tests/resend_order.rs`:
  - resends delivered to A before B's newer column are held as
    `AwaitingNewerWrite` and applied in the call that brings the newer
    column (US4-3, FR-019);
  - a resend with a missing required cell keeps the row held, listed in
    `held_groups()` (US4-5).
- [X] T047 [P] [US4] `src/database/tests/resend_concurrent.rs`: a third
  store edits another column of the row with an HLC between the old value
  and B's update, and its edit wins on every store (US4 independent test).
- [X] T048 [P] [US4] `src/database/tests/resend_replay.rs`:
  - a replay of the delete on B adds no resend entry (US4-7, FR-021);
  - two stores that kept the row resend the same columns, and A applies
    them once (US4-6).
- [X] T049 [US4] Fan-out (`src/crdt/apply/delete_propagation.rs:229`):
  - when it keeps a row, queue every shipped column not newer than the
    delete, under the apply transaction's HLC of this store;
  - remove `restamp_row`, `RestampSpec`, `columns_to_restamp` and the
    restamp doc from `src/crdt/apply/resurrect.rs`, keeping only the
    keep-or-delete decision helpers;
  - drop `HlcService::restamp_timestamp_and_persist` (`src/crdt/hlc.rs`)
    if nothing else uses it (FR-017, FR-022).
- [X] T050 [US4] Shadow exemption, in `load_delete_shadow_map`,
  `insert_suppressed_by_deletes` and the apply phases
  (`src/crdt/apply/attempt.rs`):
  - a row that exists, or that the same apply writes a column of newer
    than its delete, is not shadowed;
  - its older columns go through LWW (FR-019).
- [X] T051 [US4] `classify`:
  - a resent change (`delivered_at` set) for a row that is neither present
    nor brought back in the call is held as `AwaitingNewerWrite`;
  - a change without `delivered_at` is shadowed as before;
  - held groups of that reason are retried with every apply that writes
    their row.
- [X] T052 [US4] Update `src/database/tests/delete_conflict.rs` and the
  sync-model checks that assumed a restamp, e.g. the `exchange` helper's
  second round.

**Checkpoint**: T045 to T048 pass. The whole suite is green.

**Implementation notes (Phase 7)**:

- Design change against R10 as first written (research R10, spec FR-018,
  FR-019 and US4-3 amended): the fan-out queues every column the kept row
  ships, the newer ones included, so a resend brings the row back by
  itself in any order. `HeldReason::AwaitingNewerWrite` is dropped: a hold
  until a newer write would never end for a row whose delete wins for good,
  and with the upgrade's one delivery per table it would hold the whole
  delivery. T046 tests the order case and the held incomplete row; T051
  needs no code.
- T050 needed no code: `insert_shadowed` already compares the newest
  staged HLC of the row group and is skipped for an existing row. The
  tests of T045 to T048 cover it.
- One delivery HLC per apply call, taken from this store's clock when the
  first kept row is queued.
- Shared test helpers, including a relay that pushes by delivery cursor,
  are in `src/database/tests/resend_support.rs`.
- The eight tests ignored in Phase 3 run again: `delete_conflict` (the
  restamp signature test became
  `a_kept_row_ships_again_under_its_original_hlcs_and_signatures`),
  `convergence` and both `sync_model` convergence tests. The sync model's
  relay pushes and pages by delivery HLC.

---

## Phase 8: User Story 5 - signing cannot be switched off in production (P2)

**Independent test**: T053.

- [X] T053 [P] [US5] A `compile_fail` doc test on `SignatureProvider`
  (`src/signature.rs`) that names `NoopSignatureProvider`.
  - CI runs `cargo test --doc` without `test-support`, so it must fail to
    compile there (US5-1, FR-023).
  - A `test-support` build names it in `src/signature/tests.rs` (US5-2).
- [X] T054 [US5] Document the provider contract on `SignatureProvider`:
  - what is signed;
  - the three verdicts;
  - that a missing signature is invalid;
  - how local signatures are encoded;
  - that `sign_columns` is called once per transaction (FR-024).


**Implementation notes (Phase 8)**:

- The doc example is `compile_fail` without `test-support` and an ordinary
  example with it (`cfg_attr` on the doc attribute), so `cargo test --doc`
  passes on both feature sets and fails to compile only where it must.
- `Error::UnexpectedSignatureUnderNoop` is removed: since verification
  answers with a `Verdict`, nothing raised it.

---

## Phase 9: Polish and cross-cutting

- [X] T055 [P] `tests/sync_model/` and `tests/held_changes_convergence.rs`
  run with the test signer and assert, after convergence (SC-003, SC-006):
  - every value on every store verifies;
  - every HLC on every store comes from a write in the scenario.
- [X] T056 Measure SC-005.
  - Extend `tests/sign_cost.rs` (T002) to run alternating pairs: a
    constant-bytes provider against a test-only switch that disables
    signing.
  - Write the figures into `specs/003-signed-changes/cost.md`.
  - The crate's overhead must stay at most 5%; otherwise profile and fix
    before continuing. Measured +77%, optimized to about +58%; the operator
    revised SC-005 to 70% (see `cost.md`).
- [X] T057 [P] README:
  - scope bullets for signed changes and resend;
  - a section "Upgrading to 0.7" with the steps a consumer takes:
    - a real provider instead of `NoopSignatureProvider`;
    - `Verdict` from `verify_column`;
    - `delivered_at` carried through storage, relay and paging;
    - order and filter by `delivery_hlc()`;
    - `RefusalReason::Signature` as a security event;
    - `retry_held()` when the provider learns signers;
    - the one-time upgrade pass and resend traffic.

  Update the docs of `apply_remote_changes`, `ApplyPolicy`, `ApplyReport`
  and `ColumnChange`.
- [X] T058 Run the checks:
  - `cargo fmt --all --check`;
  - `cargo clippy --all-targets -- -D warnings` with
    `--features raw-connection,test-support` and with
    `--no-default-features --features test-support`;
  - `cargo test --all-targets` on both;
  - `cargo test --doc` without `test-support`;
  - `python3 .code-checks/check.py`;
  - no source file over 500 lines.
- [X] T059 Commits and PR:
  - the breaking commits carry `!` and a `BREAKING CHANGE:` footer with
    the steps of T057, so release-plz raises the version to 0.7.0;
  - mark the tasks done here;
  - open the PR and post `@coderabbitai review`.

---

## Dependencies & execution order

- **Phase 1:** T001 first, then T002.
- **Phase 2:**
  - T003, T004, T005, T008, T010 and T011 are parallel;
  - T006 comes before T007 and T008;
  - T009 can run in parallel but touches many files, so run it alone.
- **Phase 3 (US1):**
  - tests T012 to T015 first;
  - then T016 → T017 → T018 → T019 → T020;
  - T021 after T020; T022 after T021; T023 last.
- **Phase 4 (US2)** after Phase 3:
  - tests T024 to T027 first;
  - then T028 → T029 → T030 → T031 → T032.
- **Phase 5** after Phase 4: T033 first, then T034 → T035 → T036 → T037 →
  T038.
- **Phases 6 (US3) and 7 (US4)** after Phase 5; they are independent of
  each other but share `classify.rs`, so run them one after the other.
- **Phase 8** after Phase 2.
- **Phase 9** after all stories; T056 after all code.

## Parallel examples

- Phase 2: T003, T004, T005, T010, T011 together.
- Phase 3 tests: T012 to T015 together.
- Phase 4 tests: T024 to T027 together.
- Phase 6 tests: T039 to T042 together; Phase 7 tests: T045 to T048
  together.

## Implementation strategy

- **MVP: Phases 3 and 4.** Every local write is signed, and unsigned or
  forged changes are refused per group. That closes the security hole.
- **Phase 5 and US3** make the switch for existing vaults.
- **US4** replaces the restamp.
- **US5 and Phase 9** finish the contract and the evidence.
- **Delivery:** one PR and one release, 0.7.0. haex-vault adopts it with a
  real provider, which is its own work.
