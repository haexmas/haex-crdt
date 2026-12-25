# Feature Specification: Served progress stays below held groups

**Feature Branch**: `008-served-progress`

**Created**: 2026-12-11

**Status**: Draft

**Input**: Gap found while haex-vault merges its spec 118 (adopting 0.6) with its own fix #1360. A store reports its
per-origin progress to a peer it serves, and the peer takes that progress over once it applied every page. The progress
counts every group the store received, held ones included, but a held group is not in the store's tables, so the peer
never gets it and still counts it as received. Add a progress for serving that stays below every group the store holds.

## Context

The crate records, per origin, the newest HLC a store received from it: applied, held or finally skipped. A consumer
asks a peer for what lies beyond this progress. When the peer has served everything, the consumer raises its own
progress to the peer's.

A consumer serves a peer from its tables. A group the crate holds (a table or column of an extension this device lacks,
a row whose cells are still incomplete, a signer no list names yet) is not in the tables. Its origin's progress is past
it anyway, because the store received it. A peer that pulls from this store raises its progress past the held group
without having it. When that peer later pulls from the group's origin, it asks from beyond the group and never gets it.

Example: device B has no extension `notes` and holds origin A's groups for it. Device C has the extension and pulls
from B. C's progress for A now covers the held groups, which C never received. A pull of C from A brings only what A
wrote after them.

haex-vault closed the same gap for its own park system in #1360 (`Replica::served`, `cap_below_parked`). haex-vault
spec 118 replaces that system with the crate's holds, so the cap has to come from the crate.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A peer is never told it has what the store only holds (Priority: P1)

A store that holds groups of an origin reports, to a peer it serves, a progress for that origin that stays below the
oldest of those groups. The peer therefore keeps asking for them, from this store once it can deliver them or from any
other store that can.

**Why this priority**: Without it, a group held on one device is lost for every device that syncs through it. The data
is gone on those devices without any error.

**Independent Test**: A store applies groups of an origin, then holds a later one. Its served progress for that origin
is just below the held group, while its progress is at or beyond it.

**Acceptance Scenarios**:

1. **Given** a store that holds a group of origin A at HLC h, **When** a consumer asks for the served progress, **Then**
   the value for A is below h and at or above every group of A the store applied before h.
2. **Given** a store that holds several groups of A, **When** a consumer asks for the served progress, **Then** the
   value for A is below the oldest of them.
3. **Given** a store that holds groups of A and nothing of origin B, **When** a consumer asks for the served progress,
   **Then** the value for B equals the progress for B.
4. **Given** a peer that takes over the served progress of a store holding a group of A, **When** the peer later pulls
   from A, **Then** it asks from below that group and receives it.

---

### User Story 2 - The cap lifts once the store can deliver (Priority: P1)

When a held group applies, or is discarded, the store no longer caps its origin there. A store that holds nothing and has no
floor serves its full progress, so a peer is not sent back to data it already has.

**Why this priority**: A cap that stayed would make every peer ask for the same changes again on every pull.

**Independent Test**: Hold a group, then let it apply; with no floor set, the served progress equals the progress again.

**Acceptance Scenarios**:

1. **Given** a store whose held group of A applies, **When** a consumer asks for the served progress, **Then** the value
   for A equals the progress for A, unless another group of A is still held or A has a floor.
2. **Given** a store that discards a held group of A, **When** a consumer asks for the served progress, **Then** the cap
   of that group is gone.
3. **Given** a store that holds nothing and has no floor, **When** a consumer asks for the served progress, **Then** it
   equals the progress.

---

### Edge Cases

- A held group whose HLC has time 0: nothing of its origin lies below it, so the served value for that origin is below
  every real HLC of that origin.
- A held group whose origin has no progress (for instance one a consumer imported): the served progress does not name
  that origin either, so a peer is not told it has anything of it.
- A group refused at its scope's limit is not held, and not in the tables either. The floor it set caps the served
  progress below it, also when the stored progress already lies beyond it (the pull that refused it asked from below a
  group fetched again). Floors and held groups combine as `begin_pull` combines floors and groups to fetch again; the
  floor still does not lower the stored progress. `begin_pull` keeps the floor as a pending request until
  `finish_pull` (spec 013); wherever this spec says floor, the served progress honours that request the same way.
- A group held for a fresh copy: capped like every held group.
- A group a store holds under its delivery stamp (a change sent again later): capped by that stamp's origin and HLC,
  the same keys the progress uses.
- Rows a consumer serves that mix cells below and above the cap: deciding which rows to send stays the consumer's, as
  the consumer builds the pages from its tables.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The crate MUST offer a served progress: per origin, the progress, lowered to just below the oldest group
  the store holds from that origin.
- **FR-002**: The served progress MUST be read in one consistent view with the held groups, so that a group applied or
  held concurrently is counted on one side only.
- **FR-003**: An origin without a held group and without a floor MUST have the same value in the served progress as in
  the progress; a floor caps its origin below it like a held group (see Edge Cases). The
  served progress MUST NOT name an origin the progress does not name, and MUST NOT be above the progress anywhere.
- **FR-004**: A held group whose HLC has nothing below it MUST cap its origin below every real HLC of that origin.
- **FR-005**: The progress a consumer requests with (`progress`, `begin_pull`) MUST NOT change.
- **FR-006**: The change MUST be additive to the public API and MUST NOT change stored data or the wire format. It
  ships as a patch release.

### Key Entities

- **Progress**: per origin, the newest HLC the store received from it, applied, held or skipped.
- **Served progress**: per origin, the progress capped below the oldest group the store holds from it; what a store
  may report to a peer it serves.
- **Held group**: a transaction group the store keeps without applying it yet, with its origin and HLC.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: In a three-store test (origin, relay that holds, receiver), the receiver gets every group of the origin
  after pulling from the relay and then from the origin, with none missing.
- **SC-002**: A store with nothing held and no floor serves exactly its progress.
- **SC-003**: haex-vault spec 118 replaces its `Replica::served` cap of parked groups with the served progress and its
  serve tests of #1360 pass against the release.
- **SC-004**: The existing test suite passes unchanged.

## Assumptions

- The consumer reads the served progress before it scans its tables for a pull, under the same exclusion it uses for
  its writes, as haex-vault does with its progress today.
- Which rows of a capped origin a consumer sends, and whether it keeps a row's cells together, stays in the consumer's
  serving code (haex-vault #1360, `without_capped_rows`); the crate supplies the cap.
- haex-vault re-pins to the release in its spec 118.
