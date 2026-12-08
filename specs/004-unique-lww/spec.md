# Feature Specification: Concurrent UNIQUE claims converge by LWW

**Feature Branch**: `004-unique-lww`

**Created**: 2026-12-08

**Status**: Draft

**Input**: Operator decision (2026-12-08), after the sync model found two stores that never converge: "hätte gesagt, wir bleiben bei LWW" — confirmed with "ja" for the rule below. Two stores give two different rows the same value in a `UNIQUE` index without seeing each other; the newer claim keeps the value, the older claim is cleared on every store.

## Context

The crate merges per cell: each cell keeps the write with the newest HLC.
A `UNIQUE` index adds a rule across rows that per-cell merging cannot see.
When store A gives note `r1` the slug `q` and store B, unaware, gives note
`r2` the slug `q`, no cell has two writes: `r1.slug` was written once, and
so was `r2.slug`. Per-cell LWW keeps both, and the index forbids exactly
that combination.

Since spec 002 the crate holds a transaction group whose write fails a
`UNIQUE` constraint and retries it whenever the store applies again. That
is right when the value is about to be released: a store moved `q` from
`r1` to `r2` in two transactions, and the claim on `r2` arrived before the
release on `r1`. For a true collision the release never comes. Store A
keeps `r1 = q` and holds B's claim; store B keeps `r2 = q` and holds A's.
The stores never converge, and in a peer-to-peer sync every later group
that writes `r1` or `r2` waits behind the held one, so those rows stop
syncing altogether.

The sync model (`tests/sync_model`) reproduces this within a few hundred
random scenarios as soon as the schema has a `UNIQUE` column, including a
case without any slug edit on the second store: a row deleted on one store
and kept by a newer edit on another comes back with its old slug, which
the deleting store had meanwhile given to a different row.

## Terms

- **Claim**: the values a row holds in the columns of one `UNIQUE` index,
  when none of them is `NULL` (`NULL`s never collide).
- **Claim HLC**: the newest HLC among the row's cells in those columns.
- **Collision**: two different rows whose claims on one index are equal.
- **Newer claim / older claim**: the claim with the newer / older claim HLC.
- **Clear**: a local write that sets the older claim's nullable index
  columns to `NULL`, stamped as a write of the store that makes it.

## User Scenarios & Testing *(mandatory)*

The users of this feature are developers who build an application on the
crate, and through them the people whose data that application syncs.

### User Story 1 - Concurrent claims of one unique value converge (Priority: P1)

Two devices of one person, offline from each other, each give a different
note the same unique name. Once they sync, both devices show the same
notes: the note that took the name later keeps it, the other one has no
name. Nothing stays held, and both notes go on syncing every later edit.

**Why this priority**: It is the divergence the model found; without it a
single collision splits the stores for good and freezes the rows involved.

**Independent Test**: Two stores share rows `x` and `y`. A sets `x.slug =
s`, then B sets `y.slug = s`. After the stores exchange their changes a few
times, both hold `x.slug = NULL`, `y.slug = s`, every other cell of both
rows as written, and no held group.

**Acceptance Scenarios**:

1. **Given** a store that holds the newer claim, **When** the older claim
   arrives, **Then** the store writes the older claim's row with its
   nullable index columns set to `NULL`, applies the rest of that group,
   and offers the clear as its own change on the next scan.
2. **Given** a store that holds the older claim, **When** the newer claim
   arrives, **Then** the newer claim is held as in spec 002, and the
   store's own row keeps its value.
3. **Given** that held newer claim, **When** the clear arrives, **Then**
   the older claim's columns become `NULL`, the held group applies in the
   same call, and nothing stays held.
4. **Given** a third store, **When** it receives both claims and the clear
   in any order and across any batch boundaries, **Then** it ends with the
   same rows as the other two stores and holds nothing.
5. **Given** collisions on two `UNIQUE` indexes of one table in one write,
   **When** the older claims arrive, **Then** each index is resolved the
   same way.

---

### User Story 2 - A value moved between rows is not lost (Priority: P1)

A device moves a unique value from one row to another in two transactions:
first it gives row `x` a new value, then it gives `y` the old one. Another
device receives the second transaction first. It waits for the first,
as today, and ends with exactly the values the moving device wrote.

**Why this priority**: Resolving collisions must not turn an ordinary
out-of-order delivery into data loss; the release must win, not a clear.

**Independent Test**: B holds `x.email = mail`, then writes `x.email = old`
and afterwards `y.email = mail`. A receives the second group before the
first. A ends with `x.email = old`, `y.email = mail`, no clear is written,
and nothing stays held.

**Acceptance Scenarios**:

1. **Given** a store that holds the older claim, **When** a newer claim on
   the same value arrives before the release of the older one, **Then**
   the store writes no clear, holds the newer claim, and applies it when
   the release arrives.

---

### User Story 3 - A collision that cannot be cleared stays visible (Priority: P2)

A table makes its unique column `NOT NULL`, or uses a partial or an
expression index. Such a claim cannot be cleared without inventing a value.
The collision stays held as today, and the developer sees it in the held
groups with the constraint as its reason, to resolve it in the
application.

**Why this priority**: The crate must not make up data; the existing hold
is the honest outcome, and it must stay as it is.

**Independent Test**: The same two-store collision on a `slug TEXT NOT NULL
UNIQUE` column leaves each store with its own claim and one held group
whose reason names the `UNIQUE` constraint.

**Acceptance Scenarios**:

1. **Given** a collision on an index whose columns are all `NOT NULL`,
   **When** the older claim arrives, **Then** nothing is cleared and the
   group is handed to the apply policy as today (held by the default
   policy).
2. **Given** a collision on a partial or an expression `UNIQUE` index,
   **When** either claim arrives, **Then** the behaviour is unchanged from
   spec 002.

---

### Edge Cases

- **Release in the same batch.** The crate already retries a refused
  `UNIQUE` write after the other rows of its phase; a value released by a
  later row of the same batch lands without a clear. The collision rule
  runs only for a write that still fails after those retries.
- **Older claim inserting a new row.** The row is created with the cleared
  columns `NULL` and the rest of its cells as received.
- **Composite index with some `NOT NULL` columns.** Only the nullable
  columns of the index are cleared; one `NULL` suffices to end the
  collision.
- **Holder without HLCs.** A row whose cells carry no HLC (written before
  column HLCs existed) cannot be compared; the incoming claim is held as
  today.
- **A later write to the cleared cell.** A write newer than the clear wins
  as on any cell; a write older than the clear loses as on any cell.
- **The store with the newer claim never syncs again.** The stores with the
  older claim keep holding the newer one; they agree with each other, and
  the hold is visible through the held groups.
- **Replay.** Receiving the older claim again after the clear changes
  nothing: its cells are older than the clear.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: When a remote write fails a `UNIQUE` constraint after the
  in-call retries, the store MUST find, for each `UNIQUE` index of the
  table over plain columns and without a `WHERE` clause, the other row
  whose claim equals the incoming one.
- **FR-002**: If the store's row holds the newer claim and the index has at
  least one nullable column, the store MUST write the incoming row with all
  nullable columns of that index set to `NULL`, write the rest of the group
  as received, and stamp the cleared columns as its own local write, newer
  than both claims.
- **FR-003**: The clear MUST be offered by the next scan like any local
  write and mark its table dirty. Its cells MUST be stamped with an HLC of
  this store just after the newest claim, and signed at write time by this
  store's signature provider like every local write (spec 003), so every
  peer verifies them. A store whose apply policy offers no signer for its
  own writes MUST NOT write a clear; the collision goes to the policy as in
  FR-004.
- **FR-004**: If the incoming claim is the newer one, the store MUST NOT
  write a clear; the group MUST be handed to the apply policy as in spec
  002.
- **FR-005**: A collision on an index without a nullable column, on a
  partial index or on an expression index MUST be handed to the apply
  policy unchanged.
- **FR-006**: The outcome of the apply call MUST count the cleared cells,
  so a consumer can see that the store resolved a collision.
- **FR-007**: The rule MUST give the same rows on every store whatever
  order and batch boundaries the claims and the clear arrive in.
- **FR-008**: The README and the apply policy's documentation MUST describe
  the rule, the cases left to the policy, and that applying a batch can
  leave a clear to push.

### Key Entities

- **Claim**: a row's values in one `UNIQUE` index's columns, with its claim
  HLC.
- **Clear**: a local write setting an older claim's nullable index columns
  to `NULL`; it travels like any other local write.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: With a nullable `UNIQUE` column in its schema, the sync model
  converges and ends with nothing held in 100% of 1,000 scenarios for each
  of its four properties (relay and peer, concurrent and sequential).
- **SC-002**: In the two-store move scenario of User Story 2, the moved and
  the released value both arrive in 100% of delivery orders; no clear is
  ever written.
- **SC-003**: A collision on a `NOT NULL` unique column behaves exactly as
  before this feature: every existing test of held `UNIQUE` failures passes
  unchanged.
- **SC-004**: A consumer needs no code of its own to resolve concurrent
  claims on nullable unique columns.

## Assumptions

- Per-cell LWW stays the crate's rule; a cleared claim is lost the same way
  an overwritten cell is lost. The operator accepts that a long-offline
  device can take a value another row held for days, as it can overwrite a
  cell edited in the meantime.
- Unique values are set through the application's own check (a local
  write cannot collide, SQLite refuses it), so a collision only arises
  between stores.
- Spec 003 (signed changes) changes how a local write is signed, not when a
  clear is written; the clear follows whatever signs a local write. Since
  spec 003 a peer refuses an unsigned change, so an unsigned clear would
  never converge: the clear is signed or not written.
- Primary keys are not covered: two stores inserting the same primary key
  write the same row, which per-cell LWW already merges.
