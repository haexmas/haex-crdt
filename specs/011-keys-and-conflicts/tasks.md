---

description: "Tasks for natural keys, merge indexes and a conflict table"
---

# Tasks: Natural keys, merge indexes and a conflict table

**Input**: Design documents from `specs/011-keys-and-conflicts/`

**Prerequisites**: [plan.md](plan.md), [spec.md](spec.md), [research.md](research.md), [data-model.md](data-model.md),
[contracts/api.md](contracts/api.md), [quickstart.md](quickstart.md)

**Tests**: Included. The spec gives every story an independent test and the success criteria run on the sync model;
tests are written first and must fail before the code that makes them pass.

**Organization**: Phases follow the delivery order of research R10, one pull request per slice: US1 + US5, then US3 +
US4, then US2. Every task names its files; paths are repository-relative.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an unfinished task)
- **[Story]**: the user story of spec.md the task serves

---

## Phase 1: Setup

No setup: the crate, its toolchain and its test harness exist. Work happens in the worktree on branch
`011-keys-and-conflicts`.

---

## Phase 2: Foundational (behaviour-preserving extractions)

**Purpose**: the three "Extended" entries of the plan's Reuse section that later stories build on. Each leaves every
existing test green and changes no behaviour.

- [x] T001 Move `check_primary_key`, `is_foreign_key` and `key_admits_null` from `src/crdt/trigger/mod.rs` into the new
  `src/crdt/trigger/key_rules.rs` unchanged and re-export them from `src/crdt/trigger/mod.rs`; callers
  `src/db/init.rs` (`ensure_triggers_for_all_tables`) and the trigger setup keep compiling unchanged. Run
  `cargo test --all-features`.
- [x] T002 [P] Draw `unique_indexes`, `UniqueIndex` and `UniqueColumn` out of `src/crdt/apply/unique.rs` into the new
  `src/crdt/unique_index.rs`. The description gains `name: String`, `partial: bool` (`pragma_index_list.partial = 1`),
  `has_expression: bool` (an `pragma_index_xinfo` key row with `cid = -2`) and `is_merge: bool` (name ends in `_merge`),
  and no longer drops partial or expression indexes; `unique::resolve` filters them out at its call site so apply
  behaves exactly as before. Add unit tests in `src/crdt/unique_index/tests.rs` for: inline `UNIQUE` (name
  `sqlite_autoindex_*`, never merge), `CREATE UNIQUE INDEX x_merge`, a partial index, an expression index, a `NOCASE`
  collation, nullable versus `NOT NULL` columns, and a key index (left out).
- [x] T003 Draw the "write cells as this store's own write" part of `clear_and_stamp` and `stamp_cleared`
  (`src/crdt/apply/unique.rs`) into the new `src/crdt/apply/local_write.rs`: set given cells of one row to given values
  under a given stamp, raise the row HLC, merge the stamp into `haex_column_hlcs_no_sync` for exactly those columns,
  mark the table dirty, queue each cell for resend under one delivery HLC, and sign the cells with
  `sign_stored_columns`. Return the stamp and the delivery HLC so a later write of the same transaction can share them
  (research R6). `stamp_cleared` becomes its first caller; `src/database/tests/unique_conflict.rs` and
  `src/crdt/apply/tests/unique_signer.rs` stay green.

**Checkpoint**: `cargo test --all-features` green, no behaviour change.

---

## Phase 3: User Story 1 - A row is keyed by what identifies it (Priority: P1) 🎯 MVP

**Goal**: composite keys and keys holding references set up, sync and merge cell by cell.

**Independent Test**: a table keyed by two foreign-key columns syncs between two stores into one row with the newer
values (quickstart scenario 1).

### Tests for User Story 1

- [x] T004 [P] [US1] Rewrite `src/crdt/trigger/tests/key_rules.rs`: a key of several columns and a key column that is a
  foreign key now set up; a missing key and a key column that admits `NULL` are still refused with
  `PrimaryKeyMissing` / `PrimaryKeyNullable`.
- [x] T005 [P] [US1] New `src/database/tests/composite_keys.rs` (register in `src/database/tests/mod.rs`): table
  `note_tags (note_id TEXT NOT NULL REFERENCES notes(id), tag_id TEXT NOT NULL REFERENCES tags(id), label TEXT,
  PRIMARY KEY (note_id, tag_id))`; two stores insert the same key with different `label`, exchange, both hold one row
  with the newer `label` and verifying signatures; a delete on one store and a newer re-insert on the other converge to
  the re-inserted row.

### Implementation for User Story 1

- [x] T006 [US1] In `src/crdt/trigger/key_rules.rs` accept keys of several columns and foreign-key key columns; keep the
  `NULL` check on every key column. Remove `CrdtSetupError::PrimaryKeyComposite` and `PrimaryKeyForeignKey` from
  `src/crdt/trigger/mod.rs` and rewrite the doc comments: a row's key values travel as the crate ships them, hiding them
  is the transport's task. This commit is `feat(setup)!: ...` with a `BREAKING CHANGE:` footer (FR-017).
- [x] T007 [US1] Update `src/database/tests/key_rules_on_open.rs` to the new rule (composite and foreign keys open, a
  nullable key column still fails the open).
- [x] T008 [US1] Add a composite-key join table to the sync model: `tests/sync_model/schema.rs` (`MIGRATIONS`, `TABLES`)
  and operations inserting, editing and deleting join rows in `tests/sync_model/ops.rs`; run
  `cargo test --test sync_model`.

**Checkpoint**: US1 green on its own.

---

## Phase 4: User Story 5 - A collision without a resolution is refused up front (Priority: P2)

**Goal**: setup refuses every `UNIQUE` index no rule can resolve, naming table and index.

**Independent Test**: quickstart scenario 2.

### Tests for User Story 5

- [x] T009 [P] [US5] New `src/crdt/trigger/tests/unique_rules.rs`, one test per row of the setup table in
  [data-model.md](data-model.md): plain with a nullable column → sets up; all `NOT NULL` named `..._merge` → sets up;
  all `NOT NULL` other name, including an inline `UNIQUE` → `UniqueIndexUnresolvable` with
  `UniqueIndexReason::NotNullWithoutMerge`; nullable named `_merge` → sets up; partial → `Partial`; expression →
  `Expression`. Each error names table and index. Add one open-time case to
  `src/database/tests/key_rules_on_open.rs`.

### Implementation for User Story 5

- [x] T010 [US5] Add `CrdtSetupError::UniqueIndexUnresolvable { table_name, index_name, reason }` and
  `UniqueIndexReason { NotNullWithoutMerge, Partial, Expression }` in `src/crdt/trigger/mod.rs`, exported from
  `src/lib.rs`. The message for `NotNullWithoutMerge` says to move the columns into the key, make one nullable, or
  declare `CREATE UNIQUE INDEX <name>_merge`, and that an inline `UNIQUE` cannot be a merge index. The commit that
  makes setup refuse these tables (T010 with T011) is `feat(setup)!: ...` with a `BREAKING CHANGE:` footer.
- [x] T011 [US5] Implement `check_unique_indexes` in `src/crdt/trigger/key_rules.rs` on top of
  `src/crdt/unique_index.rs`, and call it right after `check_primary_key` in `src/db/init.rs`
  (`ensure_triggers_for_all_tables`) and in the trigger setup.
- [x] T012 [US5] Sweep the test schemas the new rule refuses: run `cargo test --all-features`, and for each failing
  schema with an unresolvable `UNIQUE` index keep the test's intent by moving the columns into the key, making one
  nullable, or naming the index `_merge` (candidates: `src/database/tests/held_constraint.rs`, `held_lifecycle.rs`,
  `held_unique_delete.rs`, `derived_id_rows.rs`, `insert_replace.rs`, `install_crdt.rs`, `write.rs`, `stamp.rs`,
  `failed_statement_signing.rs`, `foreign_key_baseline.rs`, `src/crdt/apply/tests/*.rs`,
  `src/crdt/trigger/tests/upsert_dirty_conflict.rs`). Turn the `NOT NULL`, partial and expression hold cases of
  `src/database/tests/unique_index_shapes.rs` into setup-refusal assertions: spec 004's SC-003 no longer holds by design.

**Checkpoint**: first pull request (US1 + US5).

---

## Phase 5: User Story 3 - A displaced unique value becomes a conflict, not a loss (Priority: P1)

**Goal**: every clear records its displaced values in `haex_conflicts`, in the same transaction and group.

**Independent Test**: quickstart scenarios 3 and 4.

### Tests for User Story 3

- [x] T013 [P] [US3] Extend `src/database/tests/unique_conflict.rs`: after spec 004's two-store collision both stores
  hold one identical open conflict (table, index, `loser_pks`, `claim_hlc`, `winner_pks`, displaced value with its HLC
  and signature); the scan ships the clear and the conflict under one transaction HLC; two stores that both detect the
  collision end with one conflict row; the two-transaction move of spec 004 US2 records none; replaying the older claim
  after the clear records none; a policy without `local_signer` records none; a receiving store whose policy holds the
  group that carries the clear holds the conflict with it, and after release holds both (FR-010).
- [x] T014 [P] [US3] New `src/database/tests/conflict_lifecycle.rs`: three stores; A resolves the conflict, then C's late
  detection arrives at A and B: it stays resolved everywhere; a new collision of the same row on the same index later
  opens a second conflict with another `claim_hlc`.

### Implementation for User Story 3

- [x] T015 [US3] Add `CONFLICTS_TABLE = "haex_conflicts"` in `src/crdt/columns.rs` beside `DELETED_ROWS_TABLE` and add
  it to `is_crate_table` in `src/database/guard.rs`.
- [x] T016 [US3] New migration `src/db/migrations/sql/0007_conflicts.sql`, registered in
  `src/db/migrations/bootstrap.rs` (`CRATE_MIGRATIONS`), creating exactly: `table_name TEXT NOT NULL`,
  `index_name TEXT NOT NULL`, `loser_pks TEXT NOT NULL`, `claim_hlc TEXT NOT NULL`, `claim_digest TEXT NOT NULL`, `winner_pks TEXT NOT NULL`,
  `displaced TEXT NOT NULL`, `resolved TEXT` (nullable: "`NULL` while open"), `haex_hlc_no_sync TEXT`,
  `haex_column_hlcs_no_sync TEXT NOT NULL DEFAULT '{}'`, `haex_column_sigs_no_sync TEXT NOT NULL DEFAULT '{}'`,
  `PRIMARY KEY (table_name, index_name, loser_pks, claim_hlc, claim_digest)`. Assert the table in `src/db/migrations/tests.rs`.
- [x] T017 [US3] In `src/crdt/apply/unique.rs` let `resolve` also capture what a conflict needs: the index name, the
  claim HLC, the holder's canonical row key (`Holder` gains it) and the displaced cells with the HLC and signature they
  carried (staged cells from the incoming change, unstaged ones from `haex_column_sigs_no_sync`). `Cleared` holds one
  such entry per resolved index.
- [x] T018 [US3] New `src/crdt/apply/conflict.rs`: `record_conflicts` writes one `haex_conflicts` row per entry through
  `src/crdt/apply/local_write.rs`, stamping and signing only the detection columns and never `resolved`
  (research R5), with `displaced` as a JSON object column → `{value, hlc, sig}`, values spelled as the crate spells
  them (`convert_value_ref_to_json`), under the clear's stamp and delivery HLC (research R6). Call it from
  `stamp_cleared`'s caller in `src/crdt/apply/phase.rs`.
- [x] T019 [US3] Sync model: after every scenario, every value a collision cleared is found in exactly one conflict on
  every store (SC-002) — check in `tests/sync_model/world.rs`, reported from `tests/sync_model/main.rs`.

---

## Phase 6: User Story 4 - The application learns of conflicts, table by table (Priority: P2)

**Goal**: apply reports newly open conflicts; read and resolve only by named tables.

**Independent Test**: quickstart scenarios 5 and 6.

### Tests for User Story 4

- [x] T020 [P] [US4] New `src/database/tests/conflict_api.rs`: conflicts on two tables, a read naming one returns only
  its conflicts; resolving the other table's conflict fails with `ConflictOutOfScope` and changes nothing; empty
  `tables` returns nothing and changes nothing; the detecting store and a store that only receives the conflict both
  list it in `ApplyOutcome::conflicts`; a group held and released by `retry_held` lists it in the retry outcome; a
  conflict that arrives already resolved is not listed; after its table is dropped, a conflict is still read and
  resolved by naming the table.

### Implementation for User Story 4

- [x] T021 [US4] Add `ConflictKey`, `Conflict`, `DisplacedValue` and `OpenedConflict` as in
  [contracts/api.md](contracts/api.md) to `src/crdt/apply/conflict.rs`, add `conflicts: Vec<OpenedConflict>` to
  `ApplyOutcome` in `src/crdt/apply/report.rs`, export the types from `src/lib.rs`. Commit as `feat(apply)!: ...`
  with a `BREAKING CHANGE:` footer (a new public field breaks struct literals).
- [x] T022 [US4] Collect opened conflicts during apply: remember the `haex_conflicts` keys an apply inserts (received,
  in the write path of `src/crdt/apply/write.rs`) or records (T018), and at the end of the call keep those whose
  `resolved IS NULL`; fill `ApplyOutcome::conflicts` in `src/crdt/apply/engine.rs` and the retry outcome in
  `src/crdt/hold` (`GroupOutcome`).
- [x] T023 [US4] New `src/database/conflicts.rs` with `Database::conflicts(&[&str])` and
  `Database::resolve_conflict(&[&str], &ConflictKey)`, shaped like `src/database/held.rs` (`with_locked_conn`); add
  `DatabaseError::ConflictOutOfScope { table_name }` in `src/db/error.rs`. `resolve_conflict` sets `resolved` with an
  `UPDATE` the crate's triggers stamp and sign, so it ships like any write; an unknown or already resolved key is no
  error.

**Checkpoint**: second pull request (US3 + US4).

---

## Phase 7: User Story 2 - Two rows found to be one merge into one (Priority: P1)

**Goal**: collisions on `_merge` indexes merge into the row with the smaller key; references and late changes follow.

**Independent Test**: quickstart scenarios 7 and 8.

### Tests for User Story 2

- [x] T024 [P] [US2] New `src/database/tests/merge_rows.rs`: two stores insert contacts with the same email under
  `CREATE UNIQUE INDEX contacts_email_merge`, each with a note referring to its contact; after exchange both hold the
  contact with the smaller canonical row key, with the newer value per cell, both notes refer to it, `merged == 1` on a
  merging store, and no conflict exists; a later edit of the merged contact from a store unaware of the merge lands on
  the survivor and the merged row stays gone; a `(note_id, tag_id)` join row whose `tag_id` points at a merged tag moves
  to the survivor's key and merges with a row already there; a chain (C into B, B into A) ends in A; two merge indexes
  colliding at once merge once; claims with equal HLCs merge too (the key decides, research R3); a survivor deleted
  concurrently by a newer delete stays deleted on every store and the merged row does not come back; a merge record that
  arrives before its survivor is held and applies once the survivor arrives; a store without a local signer holds a
  received merge record; a note referring to a contact through a two-column foreign key is rewritten in both columns.

### Implementation for User Story 2

- [x] T025 [US2] Add `MERGED_ROWS_TABLE = "haex_merged_rows"` in `src/crdt/columns.rs`, add it to `is_crate_table` in
  `src/database/guard.rs`, and a migration `src/db/migrations/sql/0008_merged_rows.sql` registered in
  `src/db/migrations/bootstrap.rs` creating exactly: `table_name TEXT NOT NULL`, `merged_pks TEXT NOT NULL`,
  `survivor_pks TEXT NOT NULL`, `haex_hlc_no_sync TEXT`, `haex_column_hlcs_no_sync TEXT NOT NULL DEFAULT '{}'`,
  `haex_column_sigs_no_sync TEXT NOT NULL DEFAULT '{}'`, `PRIMARY KEY (table_name, merged_pks)`.
- [x] T026 [US2] New `src/crdt/apply/merge.rs`, decision: when `unique::resolve` (`src/crdt/apply/unique.rs`) finds the
  collision on an index with `is_merge`, the survivor is the row whose `row_key_json` is the smaller byte string; write
  the merge record through `src/crdt/apply/local_write.rs` as a new stamped and signed write of this store; return a
  decision that tells `src/crdt/apply/phase.rs` to write the incoming cells into the survivor (incoming row merged) or to
  run the fan-out on the stored row and then write the incoming row (stored row merged).
- [x] T027 [US2] Fan-out in `src/crdt/apply/merge.rs`, run for every merge record this apply writes or receives, after
  the writes, as `propagate_deleted_rows_to_target_tables` is called in `src/crdt/apply/attempt.rs`: move each cell of
  the merged row into the survivor when newer, keeping its HLC; rewrite every foreign-key value pointing at the merged
  row in every table of `discover_crdt_tables` (`pragma_foreign_key_list`, all `seq` rows of one `id` together, `to`
  `NULL` meaning the parent's key; a foreign key whose `to` columns are the merge index's own columns needs no rewrite,
  the values are equal), keeping its HLC, moving a row whose key changes and merging it cell by cell with a row already
  at that key; remove the merged row with triggers off and no delete-log entry; re-sign every moved or rewritten cell
  with `sign_stored_columns` (spec FR-007); queue every moved or rewritten cell through the local write path under a new
  delivery HLC while preserving its cell HLC (research R4). A merge record whose survivor is not on this store yet, or
  that arrives at a store whose policy has no `local_signer`, cannot apply: its group goes to the apply policy as a constraint
  (`ConstraintDecision::Hold` under `SignatureApplyPolicy`) and applies on a later retry (research R4).
- [x] T028 [US2] Redirect in `src/crdt/apply/merge.rs`: load the merge records once per apply (as
  `load_delete_shadow_map` in `src/crdt/apply/attempt.rs`), and before the delete shadow check in
  `src/crdt/apply/row.rs` rewrite an incoming change whose row key names a merged row to its survivor and every incoming
  foreign-key value naming a merged row, following chains to the last survivor. The incoming signature is verified
  against the change as it arrived (preflight does this before the transaction opens); the rewrite comes after, and
  every rewritten cell is re-signed by this store with `sign_stored_columns` under the HLC it carried (spec FR-007).
- [x] T029 [US2] Add `ApplyReport::merged` in `src/crdt/apply/report.rs`, counted by T026. Commit as
  `feat(apply)!: ...` with a `BREAKING CHANGE:` footer.
- [x] T030 [US2] Sync model: a `contacts` table with `email TEXT NOT NULL` and `CREATE UNIQUE INDEX contacts_email_merge`,
  notes referring to contacts, operations that create contacts with clashing emails, in `tests/sync_model/schema.rs`
  and `tests/sync_model/ops.rs`; invariant: no row refers to a merged row once synced (SC-003), checked in
  `tests/sync_model/world.rs`.

**Checkpoint**: third pull request (US2).

---

## Phase 8: Polish & Cross-Cutting Concerns

- [x] T031 [P] Rewrite the README sections "Primary keys", "Two rows claiming one unique value" and "Derived ids" in
  `README.md` per FR-016: the three cases, the setup rule with the inline-`UNIQUE` note, merge indexes, the conflict
  table and its filtered API, that hiding keys is the transport's task, and that derived ids are no longer needed to key
  a row by a natural key; change the `prefs_new` example to a composite key.
- [x] T032 [P] Check that no source file touched by this feature exceeds 500 lines (`wc -l` over `src/`), and split any
  that does.
- [x] T033 Run the quickstart gates: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test --all-features`, and the sync model with 1,000 cases per property (SC-001); compare `tests/apply_cost.rs`
  against `main` to confirm that applies without collisions cost no more (plan, Performance Goals).
- [x] T034 Build haex-vault against this branch and list what breaks (expected: tables refused by the new `UNIQUE` rule,
  uses of the removed key errors); report the list for the vault spec, change nothing in haex-vault.

---

## Dependencies & Execution Order

- **Phase 2** blocks everything: T001 before US1/US5, T002 before US5 and US2, T003 before US3 and US2.
- **US1** (Phase 3) and **US5** (Phase 4) depend only on Phase 2; US5's T012 sweep comes after T011.
- **US3** (Phase 5) depends on Phase 2; **US4** (Phase 6) depends on US3 (it reads the table US3 writes).
- **US2** (Phase 7) depends on Phase 2 and, through the shared `unique::resolve` and `phase.rs`, should land after US3 to
  avoid conflicting edits.
- **Polish** after the stories it documents; T034 last.

Within a story: tests first and failing, then table/types, then logic, then the sync model.

## Parallel Opportunities

- Phase 2: T001 alongside T002 or T003 (T002 and T003 both edit `src/crdt/apply/unique.rs`, so they run one after the other).
- US1: T004 and T005.
- US5: T009 alongside T010.
- US3: T013 and T014; T015 and T016.
- US4: T020 alongside T021.
- US2: T024 alongside T025.
- Polish: T031 and T032.

## Implementation Strategy

1. Phase 2, then US1 + US5 → first pull request. MVP: composite keys work and regular indexes that can neither be
   cleared nor merged are refused at setup. A collision on an accepted all-`NOT NULL` `_merge` index may still be held
   until Phase 7 implements merging.
2. US3 + US4 → second pull request: no displaced value is lost, and consumers learn of conflicts table by table.
3. US2 → third pull request: rows found to be one merge.
4. Polish and the haex-vault check close the feature.


## Review follow-up (PR #127)

- [x] Preserve provider-owned JSON signatures in `DisplacedValue` and treat absent or `null` signatures as missing.
- [x] Deny guarded conflict-log reads regardless of CTE/accessor name; keep the view-spoofing guard.
- [x] Include a canonical displaced-cell digest in conflict identity so different snapshots with one maximum HLC cannot overwrite each other.
- [x] Track every generated clear by `(row, HLC)` and require a distinct older displaced claim in the sync-model retention oracle, with a negative regression case.

## Rework: merges through the delete log (review of PR #128, operator decision 2026-12-19)

A merge keeps no record and no alias (spec FR-004..FR-007, research R4 revised): a key that merged away is an ordinary
deleted key, so a row created under it later is a new row on every store.

- [x] T035 [US2] Remove `haex_merged_rows`: migration `0008_merged_rows.sql` and its registration, `MERGED_ROWS_TABLE`,
  its guard entries (`is_crate_table`, the guarded-read denial; keep the denial for `haex_conflicts`), its tests, and
  the shifted indices in the order-dependent tests. 0008 was never released.
- [x] T036 [US2] Remove the redirect (`src/crdt/apply/merge/redirect.rs`, `Merges`, `redirect_key` in
  `engine::plan_row_group`, the hold of a merge record without its survivor) and the retry of `ba52731` if nothing else
  needs it.
- [x] T037 [US2] Merge on every store that holds both rows, in one transaction under one `LocalStamp`: move newer cells to
  the survivor with their own HLCs, re-signed and queued for resend; rewrite every foreign-key value pointing at the
  merged row as a new stamped, signed write of this store; move a row whose key changes (cells with their HLCs, merged
  with a row already there; the row at the old key deleted through the delete log); then delete the merged row through
  the delete log with `merged_into` set to the survivor's canonical row key (new nullable synced column on
  `haex_deleted_rows`, migration `0008_merged_into`). When a delete with `merged_into` propagates to a store that still
  holds the row and wins by the ordinary rules, merge the row into the survivor first (same procedure), then delete it.
  A store without a `local_signer` merges nothing.
- [x] T038 [US2] Tests in `src/database/tests/merge_rows.rs` (adapt T024): drop the redirect, chain-via-record and
  record-before-survivor cases; add: a third store that edited the merged row and added a note to it before it learned
  of the merge ends with both on the survivor; a row created under the merged key after the merge exists on every store;
  a late edit newer than the merge's delete brings the row back and, still colliding, merges it again; a receiving store
  holding the merged row and a note to it merges on the delete, whatever the batch boundaries (note and edit land on the
  survivor); an ordinary delete plus an unrelated insert of the same value in one batch do not merge.
- [x] T039 [US2] Sync model: keep SC-003 (no reference to a merged row once synced) and add a case that re-creates a row
  under a merged key; update README, policy docs and module docs to the new behaviour.
