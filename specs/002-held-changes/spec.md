# Feature Specification: Held changes

**Feature Branch**: `002-held-changes`

**Created**: 2026-12-08

**Status**: Draft

**Input**: Operator direction: "ich möchte eigentlich schon gerne, das sämtliche logik die den sync betrifft, von haex-crdt gehandelt wird. nur so kann diese library auch in anderen projekten sinnvoll genutzt werden. wir brauchen also eine lösung, die haex-crdt handeln kann". Agreed scope: the crate holds and retries remote changes that cannot apply yet (incomplete rows, a missing table or column), retries them by itself when the missing part arrives, and discards one only when its row was deleted locally.

## Context

A store receives remote changes in batches. A change can arrive before the
store can take it:

- **Incomplete row.** The first changes of a new row arrive without a cell
  the local table requires (`NOT NULL` without a default). The missing cell
  is in a later batch, or was itself held back.
- **Missing table or column.** A newer peer writes into a table or column a
  migration on this store has not created yet.
- **A constraint that may clear later.** A `UNIQUE` value still taken by a
  row whose change is on its way, or a `CHECK` a later migration relaxes.

A transaction group always arrives whole; the gaps are between groups. The
store keeps only the newest HLC of each cell, and the scanner ships every
cell with that HLC. A group is therefore what is left of a transaction now,
not the transaction as it happened: when a later transaction changed a cell
of a row, that cell travels in the later group. The insert of one row can so
be spread over several groups, each complete in itself. In one batch the
crate merges them per row, but across batches (a page or chunk boundary, two
pulls, or one of the groups held for another reason) the earlier group
arrives without the cell. Schema reaches a store on its own path too: a
migration can run after the data written against it arrives.

Today the crate applies what it can and reports the rest as skipped. Since
0.5 the default policy skips a row whose write fails a constraint instead of
aborting the batch. A skipped change is gone: the sender has moved its own
progress past it and does not send it again. The crate leaves it to every
consumer to notice, store and retry such changes.

haex-vault, the one consumer, does that with about two thousand lines of its
own: an in-memory hold for incomplete rows during one pull, a parking table
for extension tables, a replay loop, a per-origin progress vector that stops
below what is held, byte limits, and a refetch of changes that can never
apply locally. With 0.5's constraint skip, two of its paths lose data
silently: an incomplete row that is still incomplete on the last page of a
pull is skipped, and a replayed group whose row is skipped is deleted from
the parking table anyway. Another project using the crate would have to
build all of this again, and would most likely not.

This feature moves the generic part into the crate. A consumer keeps only
what is its own business (in haex-vault: extensions, purges, development
versions, the device list, status shown to the user, the transport).

## Terms

- **Transaction group**: all changes of one batch that carry the same HLC,
  that is, one local transaction of one origin. It is the unit that is held,
  retried and released, so a transaction never lands in part.
- **Origin**: the replica (device) whose HLC a change carries.
- **Held group**: a transaction group the store keeps durably because it
  cannot apply yet, with the reason why.
- **Hold scope**: an optional key a consumer gives a group (haex-vault: the
  extension). Later groups of the same scope wait behind a held one, so a
  consumer can keep the order of everything it treats as one unit.

## User Scenarios & Testing *(mandatory)*

The users of this feature are developers who build an application on the
crate, and through them the people whose data that application syncs.

### User Story 1 - No remote change is lost because it came too early (Priority: P1)

A developer applies remote batches as they arrive. When a transaction group
cannot apply yet, the store keeps it, says so in the outcome of the call,
and applies the rest of the batch. As soon as the missing part is there, in
a later batch or because a migration created the table or column, the store
applies the held group by itself. The developer writes no storage, no
retry loop and no bookkeeping for this.

**Why this priority**: It is the data loss the operator wants fixed, and it
is what every consumer otherwise builds again.

**Independent Test**: Two stores. B creates a row in two transactions; A
receives the second transaction first, then the first. Separately, B writes
into a column A has no migration for yet; A runs that migration afterwards.
In both cases A ends with exactly B's data, without the test calling
anything but apply and migrate.

**Acceptance Scenarios**:

1. **Given** a batch whose group inserts a new row without a required cell,
   **When** it is applied, **Then** the group is held, the outcome names it
   as held for an incomplete row, and the other groups of the batch apply.
2. **Given** that held group, **When** a later batch brings the missing
   cell, **Then** the row lands complete in the same call, and nothing for
   it stays held.
3. **Given** a group that writes into a table or column the store does not
   have, **When** a migration later creates it, **Then** the held group is
   applied when the migration commits, without a further call.
4. **Given** a group whose write fails a `UNIQUE`, primary-key or `CHECK`
   constraint, **When** it is applied, **Then** it is held, not skipped, and
   retried whenever the store applies or migrates again.
5. **Given** a held group, **When** the store is closed and reopened,
   **Then** the group is still held and is retried as before.
6. **Given** a held group for a row, **When** that row is deleted locally
   or by a remote delete newer than the group, **Then** the group is
   discarded and the outcome says so. This is the only way the crate itself
   discards a held group.
7. **Given** a group that inserts a row the delete log already shadows,
   **When** it is applied, **Then** it is skipped as today, not held.

---

### User Story 2 - Sync progress never moves past what was not kept (Priority: P1)

A developer asks the store, before each pull, how far it has received
changes from each origin, and sends that to the peer. The store answers
with a per-origin progress that it advances in the same transaction as the
apply. A group that landed or is held counts as received. A group that was
neither applied nor kept, because the call was refused or a hold limit was
reached, keeps that origin's progress below it, so the peer sends it again.

**Why this priority**: Holding is only safe if progress and holding are
decided together. Kept apart, a consumer can advance past a change that
was never stored, which is exactly the loss of User Story 1.

**Independent Test**: Apply a batch with groups from two origins, one of
which hits the hold limit. The progress of the other origin covers its whole
batch; the progress of the first stops just below the refused group. A
second apply of the resent groups advances it.

**Acceptance Scenarios**:

1. **Given** a batch that applies completely, **When** the call commits,
   **Then** each origin's progress is the newest HLC it had in the batch.
2. **Given** a batch with a held group, **When** the call commits, **Then**
   the origin's progress includes the held group.
3. **Given** a batch whose group is refused because its hold scope is full,
   **When** the call commits, **Then** that origin's progress stays below
   the refused group, and the outcome names the refused group and why.
4. **Given** a batch that fails as a whole, **When** the call returns,
   **Then** no origin's progress has changed.
5. **Given** a group the store already has (applied or held), **When** it
   arrives again, **Then** it is neither applied twice nor held twice.

---

### User Story 3 - The consumer decides what else waits (Priority: P2)

A developer has reasons of their own to keep a group back: in haex-vault, an
extension whose data is being purged, or a development version that owns
the tables on this device. The developer's policy can answer "hold this
group, for this reason, in this scope", and is asked again on every retry.
Later groups of the same scope wait behind it. The developer can discard
held groups by scope and HLC (for a purge), list them, and see their
reasons and sizes.

**Why this priority**: Without it haex-vault would have to keep its own
parking for these reasons, and the two stores would have to agree on order.
It builds on User Story 1.

**Independent Test**: A policy holds every group for one table while a flag
is set. Groups for that table and later groups in its scope are held, other
tables apply. Clearing the flag and calling retry applies them in HLC order.

**Acceptance Scenarios**:

1. **Given** a policy that holds a group with a reason and a scope, **When**
   the batch is applied, **Then** the group is held with that reason, and
   later groups of that scope in this and later batches are held behind it.
2. **Given** held groups in one scope, **When** the policy no longer holds
   the first one, **Then** a retry applies the scope's groups in HLC order
   and stops at the first that still cannot apply.
3. **Given** held groups, **When** the developer discards those of a scope
   up to an HLC, **Then** exactly those are removed.
4. **Given** a retry the developer triggers (for example after their own
   registry changed), **When** it runs, **Then** it applies whatever became
   ready and reports what it applied, discarded and still holds.

---

### User Story 4 - Held changes stay within limits (Priority: P2)

A developer configures how much a hold scope may keep. When a scope is full,
the store refuses further groups for it instead of growing without bound or
dropping anything; per User Story 2 the origin's progress stays below the
first refused group, so the changes come again once space is free. The
outcome says which scope is full, so the developer can show it to the user.

**Why this priority**: Protects the store against a peer that sends a large
amount of data it cannot apply, without losing data. Needed for haex-vault's
existing 256 MiB per extension.

**Independent Test**: Set a small limit, send more held data than fits:
the excess is refused, progress waits, nothing is dropped; after the held
groups apply, the resent groups are held or applied.

**Acceptance Scenarios**:

1. **Given** a scope at its limit, **When** another group for it arrives,
   **Then** it is refused, not held and not applied, and the outcome names
   the scope as full.
2. **Given** a group refused for a full scope, **When** later groups of the
   same origin arrive in the same batch, **Then** they are refused too, so
   the origin's order is kept.
3. **Given** a group that is already held, **When** it arrives again,
   **Then** it does not count against the limit a second time.

---

### User Story 5 - A change that can never apply here is fetched again (Priority: P3)

A held group can become impossible to apply: it writes a column that a
later local migration renamed or dropped, because the sender had the older
schema. The developer's policy recognizes this (the crate cannot tell a
column not added yet from one removed) and marks the group for a fresh
copy. The store then requests that origin from just below the group on the
next pull, without lowering its stored progress, and replaces the held
group with the fresh copy, or drops the mark if the fresh copy no longer
contains it.

**Why this priority**: Rare, but without it such a group stays held
forever. It needs User Stories 1 to 3.

**Independent Test**: Hold a group for a column, rename the column locally,
mark the group. The next requested progress for its origin is just below the
group; applying the fresh copy, which uses the new name, removes the held
group and lands the value.

**Acceptance Scenarios**:

1. **Given** a held group marked for a fresh copy, **When** the developer
   asks for the progress to request, **Then** that origin's value is just
   below the group, and its stored progress is unchanged.
2. **Given** a pull that brought the origin past the marked group, **When**
   it commits, **Then** the old marked copy is gone if the peer did not
   return it; a returned copy is applied or remains held with its new payload
   and current hold reason.
3. **Given** a pull that did not reach the marked group, **When** it
   commits, **Then** the mark stays.

---

### Edge Cases

- A row built by several groups, one held and one arriving later: they are
  applied together, in HLC order, in one transaction, never one alone.
- A held group whose required cell is local-only (`_no_sync`) or a column
  the sender's schema never had: it stays held and is listed; the consumer
  may discard it. The crate never guesses a value.
- A delete marker for a table this store does not have: held like any
  group, and applied (deleting the row if it exists by then) once the table
  exists.
- A migration that drops a table with held groups: the groups stay held
  until the policy marks them for a fresh copy or the consumer discards
  them.
- A retry while another write holds the store: retries run under the
  store's own lock and are atomic per transaction group; a retry that fails
  leaves the groups held and does not affect the call that triggered it.
- A batch that is bigger than the transaction limit: refused as today,
  before anything is held.
- Groups from an origin arriving out of HLC order across calls: allowed;
  column-level LWW decides values, and progress never goes backwards.
- Foreign keys: remote changes still apply with foreign keys off, so a child
  can land before its parent. A missing parent is not a reason to hold.

## Requirements *(mandatory)*

### Functional Requirements

**Holding**

- **FR-001**: Applying a batch MUST hold, instead of skipping, every
  transaction group that writes into a table or column the store does not
  have.
- **FR-002**: Applying a batch MUST hold every transaction group that
  inserts a row which, together with the other groups for that row the call
  applies or holds, lacks a cell the table requires.
- **FR-003**: Applying a batch MUST hold every transaction group whose write
  fails a `NOT NULL`, `UNIQUE`, primary-key or `CHECK` constraint after the
  in-call retries the crate already does.
- **FR-004**: A held group MUST be kept whole: either all of its changes
  land in one transaction, or none.
- **FR-005**: Held groups MUST survive closing and reopening the store, and
  MUST be stored in the store itself, in the crate's own local-only
  bookkeeping, never synced.
- **FR-006**: A group that is already applied or held MUST NOT be held a
  second time; a fresh copy of a group marked for one MUST replace it.
- **FR-007**: Skips for reasons that are final MUST stay
  skips: an insert shadowed by the delete log, a lost LWW comparison, a
  reserved or `_no_sync` column, an invalid row identity, a table without
  CRDT metadata, and a policy's skip.

**Retrying**

- **FR-008**: Every apply call MUST first retry the held groups that its
  batch can complete, and apply them with the batch in HLC order.
- **FR-009**: Every migration and every schema-mode write MUST retry the
  held groups after it commits, without failing the migration if a retry
  fails.
- **FR-010**: The consumer MUST be able to trigger a retry, which reports
  what it applied, discarded and still holds.
- **FR-011**: A retry MUST apply the groups of one scope in HLC order and
  stop at the first that still cannot apply.

**Discarding**

- **FR-012**: The crate MUST discard a held group when every row it writes
  was deleted locally or by a delete newer than the group, and MUST report
  every discard. It MAY also remove a group marked for refetch when the peer
  serves through its HLC without returning a replacement copy. A fresh copy
  received during that pull MUST remain stored if it is held again.
- **FR-013**: The consumer MUST be able to discard held groups by scope up
  to an HLC, and to list held groups with scope, origin, HLC, reason, size
  and the tables they touch.

**Policy**

- **FR-014**: A consumer policy MUST be able to hold a group with its own
  reason and an optional scope, and MUST be asked again on every retry.
- **FR-015**: A group whose scope already has held groups MUST be held
  behind them.
- **FR-016**: A policy MUST be able to mark a held group for a fresh copy
  (User Story 5).

**Limits**

- **FR-017**: The consumer MUST be able to set a byte limit per scope and
  one for groups without a scope. A group that would exceed it MUST be
  refused, and every later group of the same origin in the same call MUST be
  refused too.
- **FR-018**: A refused group MUST NOT be applied, held or dropped silently;
  the outcome MUST name it, its origin and the full scope.

**Progress**

- **FR-019**: The store MUST keep per-origin progress, advanced in the same
  transaction as the apply, past every group that was applied, held or
  finally skipped, and never past a refused group of that origin.
- **FR-020**: Progress MUST never decrease, and MUST be unchanged by a call
  that fails as a whole.
- **FR-021**: The store MUST tell the consumer the progress to request from
  each origin: the stored progress, lowered to just below any group marked
  for a fresh copy. A pull that brings an origin past the marked group MUST
  remove the mark in the same transaction that advances its progress.

**Reporting and compatibility**

- **FR-022**: The outcome of every apply and retry MUST name each group it
  held, released, discarded or refused, with the reason, in addition to
  today's counters.
- **FR-023**: Transport stays out of the crate: it MUST NOT send, request
  or schedule anything over a network. Progress and the request values are
  data the consumer's transport reads.
- **FR-024**: The change MUST be released as a breaking version with a
  changelog entry that tells a consumer what to remove (its own hold, park,
  replay and progress code) and how to migrate data it holds today.

### Key Entities

- **Held group**: one transaction group with its origin, HLC, scope,
  reason, size, the tables and rows it touches, and whether it is marked for
  a fresh copy.
- **Origin progress**: per origin, the newest HLC the store has received,
  and the value to request after lowering for marked groups.
- **Hold limit**: bytes per scope and for groups without a scope.
- **Hold reason**: incomplete row, missing table, missing column, a
  constraint kind, queued behind an earlier held group of the scope, or a
  consumer's own reason.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: In a two-store test that delivers every transaction group of
  a random history in random order and across random batch boundaries, with
  migrations arriving at random points, both stores end with identical data
  in 100% of 1,000 runs, and no group is lost.
- **SC-002**: haex-vault, updated to the release, deletes its own hold,
  park, replay and progress code (today in `src-tauri/src/sync/` of
  haex-vault: `inbound_hold.rs`, `inbound_park*.rs`, `inbound_receive_park.rs`
  and the progress vector) and keeps only its extension-specific reasons,
  its status shown to the user and its transport; its existing sync tests
  pass.
- **SC-003**: A consumer that never holds anything (every batch applies)
  pays at most 5% more time per apply call than with 0.5.
- **SC-004**: Every apply call accounts for changes consistently:
  `applied + held + discarded + refused + every skipped_* == incoming changes + retried changes`.
  `released` is a subset of applied and is not added separately.

## Assumptions

- The transaction group (one HLC) is the unit held, as in haex-vault today.
  Applying part of a transaction was never intended; holding whole groups
  also keeps a parent and its child together.
- Without a scope, a held group makes no later group wait: column-level LWW
  makes values independent of the order groups land in, and a later group
  for the same new row is itself incomplete and held. A scope is how a
  consumer asks for more order.
- haex-vault's per-extension limit of 256 MiB is set by haex-vault as the
  limit of its scopes; the crate's default limit is the same.
- Per-origin progress moves into the crate (FR-019 to FR-021), as the
  operator wants all sync logic there; the transport that sends it stays
  outside (README "Not provided").
- haex-vault migrates its parked groups and its progress vector into the
  crate's bookkeeping once, in its own update; the crate offers a way to
  import held groups and progress for that.
- The crate cannot tell a column that is not there yet from one a local
  migration removed; marking for a fresh copy is therefore the policy's
  decision (User Story 5).
- Foreign-key orphans stay allowed during apply, as today; holding for a
  missing parent is out of scope.
