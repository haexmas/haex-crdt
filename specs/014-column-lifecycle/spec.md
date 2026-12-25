# Feature Specification: Schema changes and resends never lose or block a value

**Feature Branch**: `014-column-lifecycle`

**Created**: 2026-12-25

**Input**: Settle the open questions of sync semantics that spec 013 left out of scope: dropped
columns, updates in migrations, deletes before a table rename, forwarding of resent values, cells
of an unknown signer, and the sign of zero.

Terms: a value's _clock_ is the time of its last write, which decides who wins. A _resend_ ships an
old value once more under a new _delivery stamp_ of the resending store; clock, value and signature
stay as they were.

## User Scenarios & Testing

### User Story 1 - A dropped column never blocks sync and can come back (Priority: P1)

A schema change drops a synced column. Values that other devices wrote to it must not hold up the
rest of the data. The same name can be added again later, as often as wanted.

**Why this priority**: Today one held value for a dropped column blocks its whole scope for good.

**Independent test**: Drop a column on one store while another still writes it, exchange changes,
add the column again, and exchange changes once more.

**Acceptance scenarios**

1. **Given** a held group with values for column `a` and others, **When** `a` is dropped, **Then**
   the values for `a` are gone, the others apply, and nothing stays held because of `a`.
2. **Given** a store that dropped `a`, **When** a peer that still has `a` sends a row with it,
   **Then** the row's other values apply, the value for `a` is discarded, and progress moves on.
3. **Given** a store that dropped `a`, **When** `a` is added again and written, **Then** it is an
   ordinary new column whose values reach every peer that has it and verify there.
4. **Given** `a` was dropped and added again three times, **When** it is written, **Then** it syncs
   as in scenario 3, and no value from before a drop reappears on the store that dropped it.
5. **Given** a value for a column the store has never had, **When** it arrives, **Then** it is held
   until a schema change adds the column, as before.
6. Scenarios 1 to 4 hold for a drop by a consumer migration, by a schema-mode write, and by a
   table rebuild that leaves the column out.

### User Story 2 - An update in a migration never beats a newer edit (Priority: P1)

A migration rewrites values of an existing column. Its result replaces the value it was computed
from on every device, but loses against any later edit made elsewhere.

**Why this priority**: Today such an update can silently overwrite a user's newer edit.

**Independent test**: Two stores share a row; one edits a column, the other migrates it without
having seen the edit; exchange changes in both orders.

**Acceptance scenarios**

1. **Given** store A edited `title` after the value store B holds, **When** B runs a migration that
   updates `title` and both exchange changes, **Then** both hold A's edit, even if another column of
   the row was written later than that edit.
2. **Given** a peer that holds the value from before the migration and is already past its clock,
   **When** it pulls, **Then** it receives the migrated value.
3. **Given** two stores that ran the same migration, **When** they exchange changes in either order,
   **Then** both hold the same value.

### User Story 3 - A deleted row stays deleted after a table rename (Priority: P1)

**Why this priority**: Today a delete made before the rename is lost and the row returns everywhere.

**Independent test**: Store A deletes a row that store B still has, both rename the table, then
exchange changes.

**Acceptance scenarios**

1. **Given** that setup, **When** both exchange changes in either order, **Then** the row is gone on
   both stores.
2. **Given** a peer that already took in the delete under the old name, **When** it receives the
   delete again under the new name, **Then** nothing changes there.
3. **Given** two tables that swap names in one migration, **When** it has run, **Then** each delete
   belongs to the table that held its row.

### User Story 4 - A resent value reaches every store (Priority: P2)

Store A takes in a resent value and serves it to store C, which never talks to the store that
resent it.

**Why this priority**: It affects only setups where stores pass on the data of others, but there
the gap never closes by itself.

**Independent test**: Three stores in a line. The first resends a row, the third pulls only from
the second.

**Acceptance scenarios**

1. **Given** that line, **When** C pulls from A, **Then** C holds the full row, with the original
   clocks and signatures.
2. **Given** three stores that all exchange with each other, **When** nobody writes any more,
   **Then** the exchange comes to rest and no value is sent again.

### User Story 5 - An unknown signer cannot hold up a trusted one (Priority: P2)

**Why this priority**: Today valid values can be dropped without being requested again.

**Independent test**: Hold a group of a trusted signer, then deliver further cells of the same
write, one of them signed by an unknown key.

**Acceptance scenarios**

1. **Given** that delivery, **When** it is applied, **Then** its valid cells are kept with the held
   group and the cell of the unknown signer is not.
2. **Given** the signer becomes known later, **When** the store pulls again, **Then** it is sent the
   missing cell and applies it.
3. **Given** the unknown signer's cell turns out to be invalid, **Then** the trusted held group is
   still there and complete.

### User Story 6 - Zero has one form (Priority: P3)

**Why this priority**: Rare, but the affected value is refused by every peer.

**Independent test**: Change `0.0` to `-0.0` in a column without a type and sync it.

**Acceptance scenarios**

1. **Given** that change, **When** a peer pulls the row, **Then** its signature verifies.
2. **Given** a store with a signed `-0.0` from an earlier version, **When** it is upgraded, **Then**
   the value verifies on an upgraded peer.

### Edge Cases

- A column is dropped and added again in one migration, or in one transaction.
- A schema change that drops a column fails or is rolled back: nothing is forgotten or discarded.
- A table with a dropped column is renamed, or dropped and created again.
- An existing column is renamed to the name of a dropped one: that name is in use again.
- Names differ only in letter case.
- A held group contains nothing but values of the dropped column.
- A dropped column belongs to a table an extension owns.
- A migration updates one column twice, updates a value that has only the baseline clock, or sets
  the value it already has.
- A row is deleted elsewhere while a migration updates it: the later of the two wins as usual.
- The same delete, resend or partial delivery arrives more than once.

## Requirements

### Functional Requirements

**Dropped columns**

- **FR-001** A store MUST remember, for itself only, which columns of its synced tables were
  dropped, whichever route dropped them: consumer migration, schema-mode write, or table rebuild.
- **FR-002** With the drop, in the same transaction, it MUST remove the column's clocks, signatures,
  queued resends and held values. The rest of a held group MUST stay and be applied when nothing
  else holds it; a group left empty MUST be removed.
- **FR-003** A value arriving for a remembered column MUST be discarded once its signature is
  accepted. It MUST NOT hold, refuse or delay any other change, and progress MUST count it as done.
- **FR-004** A dropped column MUST be able to be added again under the same name at any time and any
  number of times, by creating or renaming. The store then forgets the drop, and the column behaves
  like any new one.
- **FR-005** What a store remembers MUST follow a table rename and MUST end when the table is
  dropped.
- **FR-006** A value for a column that is neither present nor remembered as dropped MUST be held as
  before.

**Updates in migrations**

- **FR-007** A value that a consumer migration changes in an existing column MUST get a clock later
  than that column's previous clock and earlier than any later edit, and MUST be signed for it. The
  clock MUST NOT derive from the row's other columns or from the time the migration ran.
- **FR-008** Such a value MUST be queued as a resend. A value the migration leaves equal keeps its
  clock and signature.
- **FR-009** Columns a migration adds and fills keep the baseline clock as before.

**Deletes and table renames**

- **FR-010** A table rename MUST move the table's recorded deletes to the new name, sign them again
  with their original clock, and queue them as resends, in the same transaction.
- **FR-011** Several renames in one migration MUST be followed as a whole, so that swapped names do
  not mix up deletes. A rebuild that ends under the same name MUST leave them alone.

**Resent values**

- **FR-012** A store that takes in a resent value or delete and changes its data by it MUST resend
  it under its own delivery stamp, with the original clock and signature.
- **FR-013** One that changes nothing MUST NOT be sent on.
- **FR-014** The progress a store reports to those it serves MUST NOT cover a resent value that it
  holds back or does not serve.

**Unknown signers**

- **FR-015** A cell of an unknown signer MUST NOT join a held group that has a trusted signer's
  cells. The new valid cells of the same delivery MUST be kept with that group.
- **FR-016** Cells left out this way MUST be requested again on later pulls, also after an
  interrupted one, until their signer is known or they are refused. They MUST NOT stop other
  changes from arriving.
- **FR-017** A cell that turns out to be invalid MUST NOT remove cells held from another delivery.

**Zero**

- **FR-018** Negative zero MUST be signed, shipped and compared as zero, in values and row keys.
- **FR-019** The upgrade MUST renew existing signatures over a negative zero, keeping the clock.

**All**

- **FR-020** Every requirement MUST have a test that fails without the change, in both arrival
  orders where two stores are involved. FR-004 MUST have its own tests for each route of FR-001.
- **FR-021** The documentation for consumers MUST describe the behaviour of dropped columns,
  including the limit named below, and of updates in migrations.

### Key Entities

- **Dropped column**: a table and column name a store has dropped and not added again. Stays on the
  device and never syncs.
- **Held group**: changes of one write that wait for something, such as a missing column.
- **Recorded delete**: table, row key and clock of a deleted row; it syncs like a value.
- **Resend**: a value or recorded delete shipped once more under a new delivery stamp.

## Success Criteria

- **SC-001** After any mix of drop, re-add, table rename and exchange in the tests, no change is
  held because of a dropped column.
- **SC-002** A column can be dropped and added again at least three times on each route, and its
  newest value reaches all stores each time.
- **SC-003** In every tested order of migration and edit, the newer edit survives on all stores.
- **SC-004** No row deleted before a table rename exists on any store after the exchange.
- **SC-005** Three connected stores hold equal data after a resend, and a further round of exchange
  sends nothing.
- **SC-006** A copy of an existing store upgrades without losing a value, and every value it ships
  verifies.

## Assumptions and scope

- The change ships as part of 0.10.0 and may break compatibility. The only consumer upgrades all its
  devices together and is switched afterwards, tested on a copy of its data first.
- **Known limit**: a device that has not run the drop yet can send an old value after the column was
  added again elsewhere. The value then lands in the new column until it is overwritten. Every
  device migrates at its own time, so remembering the time of the drop would not help. A new name is
  recommended when the meaning of a column changes; the crate does not enforce it.
- **Known limit**: ticks are left free only after timestamps this version issues. An edit an earlier
  version made on the same node one tick after the value a peer migrates, because its wall clock
  lagged, ties with the migration's result. The value whose JSON text sorts last then wins on every
  store: `9` over `10`. Clocks of different nodes never tie. The clock of a migrated value cannot
  avoid the tie and still be the same on every device.
- **Known limit**: a held change whose signature is renewed because of a negative zero carries this
  store's signature from then on, like every value renewed by that one-time pass. Withdrawing trust in
  its first signer afterwards does not stop it.
- A synced table that takes the name of a dropped one is not a rebuild of it. The dropped table's
  recorded deletes go, so they cannot hit the new table's rows. A rebuild therefore belongs into one
  migration: if one creates the new table and a later one swaps the names, deletes that a peer has not
  pulled by then are lost. A table the migration itself creates and gives the dropped one's name does
  count as its rebuild, since nothing tells the two apart.
- **Known limit**: a peer that has not run such a change yet still sends deletes of the dropped table
  under the shared name.
- Drops made before this version are not known to the store. Values already held for them stay held.
- Changes held under a table's old name are requested again by the consumer's policy, as today.
- Out of scope: the clock of a reference rewritten by a merge. All stores already agree on the
  result.
