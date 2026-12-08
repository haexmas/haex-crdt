# Implementation Plan: Concurrent UNIQUE claims converge by LWW

**Branch**: `004-unique-lww` | **Date**: 2026-12-08 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/004-unique-lww/spec.md`

## Summary

A remote write that still fails a `UNIQUE` constraint after the in-phase
retry rounds no longer goes straight to the apply policy. For each plain,
non-partial `UNIQUE` index of the table the store compares the incoming
claim with the claim of the local row that holds the value. If the local
claim is newer and the index has a nullable column, the incoming row is
written with those columns `NULL`, and once the write lands the cleared
columns are stamped with a local HLC just after the newest claim and
signed with the policy's local signer, so the next scan ships a clear every
peer verifies. In every other
case the group goes to the policy unchanged, which holds it as in spec 002.
The apply outcome counts the cleared cells. The prototype on this branch
(commit 75f347c after the rebase onto eb2ee7e) does this except the
counter and the docs, and still calls the old `restamp_row` signature.

**Update after spec 003 (2026-12-08).** Spec 003 landed on `main` first
(#88): it removed `restamp_row` and its timestamp helper, signs every
local write before `COMMIT`, and makes every peer refuse an unsigned
change. The branch was rebased onto it; the clear now stamps itself
(`timestamp_after_and_persist`, the removed helper back under a neutral
name) and is signed through spec 003's `sign_stored_columns` with the
provider the policy hands over as `ApplyPolicy::local_signer`. Phase 6 of
[tasks.md](tasks.md) holds that work.
Decisions in [research.md](research.md), terms in
[data-model.md](data-model.md), API and behaviour in
[contracts/api.md](contracts/api.md).

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher), uhlc 0.9,
serde_json. No new dependency.

**Storage**: the store's own SQLite file. No migration: the clear is an
ordinary write to consumer columns plus their HLC map and signature
map.

**Testing**: `cargo test` on both feature sets (default, `raw-connection`);
unit tests in `src/database/tests/unique_conflict.rs`; the proptest sync
model `tests/sync_model` with a nullable `UNIQUE` slug column, 1,000 cases
for SC-001

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`, published on crates.io)

**Performance Goals**: no cost on the path without a `UNIQUE` refusal; the
index lookup runs only for a write that is already refused

**Constraints**:
- The rule runs only after the existing retry rounds (spec edge case
  "release in the same batch").
- A group still lands whole or is handed to the policy whole.
- Source files stay under 500 lines; tests in separate files.
- No logging dependency: the result goes through `ApplyReport`.

**Scale/Scope**: at most 16 resolution rounds per refused row (one per
colliding index, bounded so a pathological schema cannot loop)

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

`.specify/memory/constitution.md` is the unfilled template; the governing
text is the spaex constitution (`.spaex/constitution.md`).

| Rule | Status |
|---|---|
| Spec Kit workflow: specify → plan → tasks → implement with review gates | Pass: spec approved 2026-12-08; this plan waits for review. The prototype commit is adopted through the tasks, not merged on its own |
| Work in a repository-local worktree on a topic branch, PR to `main` | Pass: `.worktrees/004-unique-lww`, branch `004-unique-lww`; PR after the sync-model test PR it builds on |
| Conventional Commits; breaking changes with `!` | Pass: the new public field on `ApplyReport` breaks struct literals, so `feat(apply)!:` with `BREAKING CHANGE:` |
| Version bumps follow semver | Pass: breaking change in 0.x gives a minor bump through release-plz |
| No squash merge | Pass: rebase or merge commit |
| Files over 500 lines split | Pass: `unique.rs` 316 lines, `phase.rs` 336 lines, `report.rs` 159 lines after the change |
| Tests in separate files | Pass: `src/database/tests/unique_conflict.rs`, `tests/sync_model/` |
| No agent attribution, no secrets, no local absolute paths | Pass |
| Phasing discipline | Pass: the divergence was found by the model and freezes rows in peer sync, which haex-vault uses |

Re-check after Phase 1: no change; the design adds no violation.

## Reuse

**Reused as it is**

- `restamp_row` / `RestampSpec`, `src/crdt/apply/resurrect.rs`: stamps the
  cleared columns with a fresh HLC, removes their signatures and marks the
  table dirty (its signature as of eb2ee7e: no policy, no
  `row_pks_json`). *Removed by spec 003; replaced by the Phase 6 entries
  below.*
- After spec 003: `sign_stored_columns` and `PendingColumn`,
  `src/crdt/sign/`: sign the cleared columns as their row holds them, with
  one provider call; `row_key_json`, `src/crdt/scanner/row_key.rs`: the
  canonical row key the signature covers, built from the schema's key
  columns as delete propagation does.
- `shipped_hlc`, `src/crdt/scanner/emit.rs`: the HLC a holder's column
  carries, the row HLC only for an empty map, so the comparison matches
  what the scanner ships.
- `hlc_is_newer`, `hlc_max`, `src/crdt/hlc.rs:405`, `src/crdt/hlc.rs:410`:
  compare claims, pick the newest seen HLC.
- `ValueConverter::convert_params`: binds the claim values for the holder
  lookup.
- `classify_constraint`, `rollback_row_savepoint`, `src/crdt/apply/write.rs`:
  tell a `UNIQUE` refusal apart and undo the failed attempt.
- `PlannedWrite`, `src/crdt/apply/phase.rs`: carries the staged values the
  rule rewrites to `NULL`.

**Extended**

- `run_phase`, `src/crdt/apply/phase.rs`: gains `hlc_service` and the LWW
  step for refusals of kind `Unique`. Callers: the three calls in
  `run_phases`, `src/crdt/apply/attempt.rs`.
- `attempt`, `src/crdt/apply/phase.rs`: returns `Attempt { Written,
  Refused(Box<Refused>), Reported }` so a refused write can be rewritten and
  tried again. Callers: `run_phase` only.
- `fetch_existing_hlcs`, `src/crdt/apply/row.rs:208`: its map parsing moves
  into a `parse_column_hlcs` helper that the holder lookup also calls, so a
  corrupt map is an error in both places. Callers unchanged.
- `ApplyReport`, `src/crdt/apply/report.rs:20`: new counter
  `unique_cleared`. Every struct literal of it breaks (0.x minor).
- After spec 003: `ApplyPolicy`, `src/crdt/apply/policy.rs`: gains
  `local_signer(&self) -> Option<&dyn SignatureProvider>`, default `None`
  (no clear); `SignatureApplyPolicy` returns its provider. Callers: none
  outside the core; custom policies keep compiling.
- After spec 003: `HlcService`, `src/crdt/hlc.rs`: gains
  `timestamp_after_and_persist`, the timestamp helper spec 003 removed with
  the restamp, for the clear's stamp.
- After spec 003: sync model `World` and `Replica`: a store's clears count
  as writes it made, for the "signed and written" property.
- `README.md` and the docs of `SignatureApplyPolicy` and
  `ApplyPolicy::on_constraint`: the rule, the cases left to the policy, and
  that an apply can leave a clear to push (FR-008).
- Sync model `tests/sync_model/schema.rs`, `ops.rs`, `scenario.rs`: the
  `slug TEXT UNIQUE` column, `Op::SetSlug`, a seeded slug.

**New**

- `src/crdt/apply/unique.rs`: finds the holder, compares claims, rewrites
  the plan, stamps the clear. Looked at: `ColumnInfo` (public struct, adding
  `notnull` would break it; `pragma_table_info` is read locally instead),
  the delete-propagation resurrection check (row against delete log, not row
  against row). Neither covers a lookup across rows by index.
- `src/database/tests/unique_conflict.rs`: the two-store and three-store
  collision tests, the `NOT NULL` case and the move case of User Story 2.
- `resolve_unique` stays in `phase.rs` (336 of 500 lines).

## Project Structure

### Documentation (this feature)

```text
specs/004-unique-lww/
├── spec.md
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/api.md
├── checklists/requirements.md
└── tasks.md            # /speckit-tasks
```

### Source Code (repository root)

```text
src/
├── crdt/apply/
│   ├── unique.rs       # new: holder lookup, claim comparison, clear
│   ├── phase.rs        # extended: Attempt, resolve_unique
│   ├── attempt.rs      # extended: passes hlc_service
│   ├── row.rs          # extended: parse_column_hlcs
│   ├── report.rs       # extended: unique_cleared
│   ├── policy.rs       # docs: on_constraint
│   ├── signature_policy.rs  # docs
│   └── mod.rs          # mod unique
└── database/tests/
    ├── unique_conflict.rs   # new
    └── mod.rs
tests/sync_model/
├── schema.rs, ops.rs, scenario.rs   # slug column
└── proptest-regressions/            # the UNIQUE case found by the model
README.md
```

**Structure Decision**: one library crate as today; the rule lives beside
the phase that calls it in `crdt::apply`.

## Delivery order

1. Extended pieces the rule depends on: `parse_column_hlcs`, the
   `Attempt` return of `attempt`, `hlc_service` through `run_phase`, the
   `unique_cleared` field.
2. User Story 1 and 2 together (both P1; the move case is the guard on the
   rule): `unique.rs`, `resolve_unique`, counting, the collision tests and
   the move test.
3. User Story 3: the `NOT NULL` test and the existing held-constraint tests
   unchanged (SC-003).
4. Sync model with the slug column, deep run of 1,000 cases (SC-001).
5. README and policy docs (FR-008).

## Complexity Tracking

No constitution violation to justify.
