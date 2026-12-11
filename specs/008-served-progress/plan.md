# Implementation Plan: Served progress stays below held groups

**Branch**: `008-served-progress` | **Date**: 2026-12-11 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/008-served-progress/spec.md`

## Summary

`Database::progress()` names, per origin, the newest HLC the store received, held groups included. A consumer that
serves a pull from its tables reports that progress, and the puller takes it over, so a group the server only holds is
counted as received by the puller without ever reaching it.

`Database::served_progress()` reads the progress and the origin and HLC of every held group in one transaction, and
lowers each origin to just below the oldest group held from it. The lowering is the one `begin_pull` already does for
groups marked for a fresh copy (including dropping an origin whose group has time 0); it moves into a shared helper so
both use it. Nothing is stored: the cap follows the held groups, so it lifts when they apply or are discarded.

## Technical Context

**Language/Version**: Rust, edition 2021, toolchain 1.96.0 (CI)

**Primary Dependencies**: rusqlite 0.40 (bundled SQLCipher). No new dependency.

**Storage**: reads `haex_crdt_origin_progress_no_sync` and `haex_crdt_held_groups_no_sync`; no new table or column, no
migration.

**Testing**: `cargo test` on both feature sets. Store tests in `src/database/tests/served_progress.rs`: a held group
caps its origin, several held groups cap below the oldest, other origins are unchanged, the cap lifts after a retry
applies the group and after `discard_held`, a group with time 0, an origin without progress; and a three-store test
(origin, relay that holds, receiver) where the receiver ends with every group.

**Target Platform**: any platform rusqlite with bundled SQLCipher builds on

**Project Type**: library (crate `haex-crdt`)

**Performance Goals**: one read of the progress table and one of the held groups' `origin, hlc` columns per call, not of
their changes (a scope may hold 256 MiB); a consumer calls it once per served pull.

**Constraints**:

- Source files stay under 500 lines: `database/held.rs` has 158, `crdt/progress.rs` 191, `crdt/hold/store.rs` 387.
- Tests live in separate files.
- Additive public API; patch release 0.6.4.

**Scale/Scope**: a handful of origins; up to thousands of held groups.

## Constitution Check

`.specify/memory/constitution.md` is the unfilled template; the governing text is the spaex constitution
(`.spaex/constitution.md`).

- **Reuse before new code**: see Reuse. The cap is the lowering `begin_pull` already does, drawn out into one helper.
- **Files ≤ 500 lines, tests in separate files**: yes, see Constraints.
- **No new dependency**: yes.
- **Conventional Commits, PR, merge without squash**: yes. The change is `fix(sync): ...`: it closes a gap through
  which a peer loses groups, and release-plz reads it as a patch.
- **No agent attribution, no secrets, no local absolute paths in committed files**: yes.

No violation.

## Reuse

**Reused as it is**

- `progress::read` (`src/crdt/progress.rs:103`): the stored progress.
- `hlc_order::compare` and `just_below` (`src/crdt/hlc_order.rs`): ordering and the HLC just below a group.
- `Database::in_transaction` (`src/database/held.rs:131`): one consistent view of progress and held groups (FR-002).

**Extended**

- `progress::begin_pull` (`src/crdt/progress.rs:119`): its loop that lowers the vector below a bound per origin, or
  drops the origin when nothing lies below the bound, becomes `lower_below(vector, bounds)` in the same file, and
  `begin_pull` calls it. Its only caller, `Database::begin_pull`, is unchanged.

**New**

- `store::oldest_per_origin(conn)` in `src/crdt/hold/store.rs`: origin → oldest held HLC, from `SELECT origin, hlc`
  only. Candidates looked at: `store::all` and `store::list` read every group's changes, which can be large;
  `hlcs_in_scope` reads one scope only.
- `progress::served(conn)` in `src/crdt/progress.rs`: `read`, then `lower_below` with `oldest_per_origin`.
- `Database::served_progress()` in `src/database/held.rs`, beside `progress()`.
- The tests listed under Testing.

## Project Structure

### Documentation (this feature)

```text
specs/008-served-progress/
├── plan.md              # This file
├── research.md          # Decisions R1–R4
├── data-model.md        # Progress, held group, served progress
├── contracts/api.md     # Database::served_progress
├── quickstart.md        # How to check the fix
├── checklists/requirements.md
└── tasks.md             # /speckit-tasks
```

### Source Code (repository root)

```text
src/
├── crdt/progress.rs                  # lower_below (drawn out of begin_pull), served
├── crdt/hold/store.rs                # oldest_per_origin
├── database/held.rs                  # Database::served_progress
└── database/tests/served_progress.rs # new store and three-store tests
README.md                             # held changes section: serve with served_progress
```

**Structure Decision**: one library crate; the change stays in the progress module and the held-groups store, and the
facade gets one method beside `progress()`.

## Complexity Tracking

No constitution violation to justify.
