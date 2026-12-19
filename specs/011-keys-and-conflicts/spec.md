# Feature Specification: Natural keys, merge indexes and a conflict table

**Feature Branch**: `011-keys-and-conflicts`

**Created**: 2026-12-19

**Status**: Draft

**Input**: Operator decisions (2026-12-19), from a design review of keys and conflict resolution: "pks sollten auch über
mehrere spalten möglich sein", the sync server's view of keys is "in der übertragungsschicht" to be hidden, and
"irgendwelche unique spalten zu nullen und dann ewig mit doppelten und unerreichbaren daten zu arbeiten ist nicht
elegant". Agreed in the review: a key may span several columns and hold references again; a `UNIQUE` index is either a
merge index or a uniqueness rule between distinct rows; a collision on the latter lands in one conflict table for all
tables, to be resolved by the application or its user; automatic merges are not recorded there.

## Context

Since 0.6 a synced table is keyed by one column holding an id, never user data or a reference to another row, because
keys travel unencrypted and a sync server could read them (`CrdtSetupError::PrimaryKeyComposite`,
`PrimaryKeyForeignKey`). Natural keys moved to `UNIQUE` indexes. Spec 005 then added derived ids for rows that every
store may create under the same natural key.

Three things went wrong with that:

- **The key rule protects the wrong layer.** Whatever the crate ships, the transport decides what a sync server sees.
  A derived id under a namespace fixed in the consumer's code is a hash anyone can compute, so a server can test a
  guessed natural key against it. Hiding keys belongs to the transport, which can address a row by a keyed hash and
  carry the key's values encrypted. The crate gains nothing by restricting the shape of keys.
- **Relations are awkward.** A join table or a detail row cannot be keyed by what identifies it, the keys of the rows it
  joins or belongs to, and has to carry a derived id plus a `UNIQUE` index instead.
- **Collisions leave unreachable data or never converge.** When two stores give two rows the same value in a `UNIQUE`
  index, spec 004 clears the older claim to `NULL`. The row keeps living without the value that identified it, its
  references stay on it, and the displaced value is gone. On an index whose columns are all `NOT NULL`, nothing is
  cleared: the group stays held on both stores until the application intervenes, and no application has the means.

This feature sorts uniqueness into three cases, each with one outcome that needs no code of the consumer's own:

| Case | Expressed as | Outcome of two stores writing it |
|---|---|---|
| Identity: same values, same thing | the primary key, of one or several columns | one row, merged cell by cell |
| Identity found later: same values mean the rows are one | a `UNIQUE` index whose name ends in `_merge` | the rows merge into one |
| Uniqueness between distinct rows | any other `UNIQUE` index | the older claim is cleared, the displaced value is kept as a conflict |

## Terms

- **Claim**, **claim HLC**, **collision**, **newer / older claim**, **clear**: as in spec 004.
- **Merge index**: a `UNIQUE` index of a synced table whose name ends in `_merge`.
- **Survivor / merged row**: of two rows that collide on a merge index, the one that stays and the one that merges into
  it.
- **Conflict**: the record of a collision on a `UNIQUE` index that is not a merge index: which row lost which values to
  which row.
- **Owner of a conflict**: the table the collision happened in.

## User Scenarios & Testing *(mandatory)*

The users of this feature are developers who build an application on the crate, among them the authors of extensions
that an application such as haex-vault runs, and through them the people whose data that application syncs.

### User Story 1 - A row is keyed by what identifies it (Priority: P1)

A developer keys a join table by the two references it joins, `(note_id, tag_id)`, and a per-device setting by
`(device, name)`. Two devices that, offline, tag the same note with the same tag, or write the same setting, end with
one row, whose cells merge by last-writer-wins. Removing the tag on one device and adding it again on another converges
like any delete and re-insert of one row.

**Why this priority**: It removes the need for derived ids and for `UNIQUE` indexes that only restate identity, and with
them the largest source of collisions.

**Independent Test**: Set up a synced table keyed by two columns, both foreign keys. Two stores insert the same key with
different values in a non-key column; after exchanging changes both hold one row with the newer value.

**Acceptance Scenarios**:

1. **Given** a table whose primary key spans several columns, **When** its triggers are set up or the store opens,
   **Then** setup succeeds.
2. **Given** a key column that is a foreign key, **When** the table is set up, **Then** setup succeeds.
3. **Given** a key column that admits `NULL`, **When** the table is set up, **Then** setup is refused as today.
4. **Given** two stores that insert the same composite key concurrently, **When** they sync, **Then** both hold one row
   with the newer value of each cell.

---

### User Story 2 - Two rows found to be one merge into one (Priority: P1)

A contacts table keys a contact by a random id and declares `UNIQUE (email)` as `contacts_email_merge`. Two devices,
offline, each create a contact for the same email address and attach notes to it. After syncing, every device holds
one contact for that address, with the newer value of each field, and every note points at it. A device that edited the
merged contact, not yet knowing of the merge, merges it itself once the merge reaches it, so its edit and its
notes land on the survivor.

**Why this priority**: It is the merge of "entries that are actually the same" that the review asked for, and it needs
no decision from the user.

**Independent Test**: Two stores each insert a contact with the same email and a note referring to it. After exchanging
changes, both hold one contact and both notes refer to it. A third store that edited the merged contact and added a
note to it before it learned of the merge ends with its edit and its note on the survivor.

**Acceptance Scenarios**:

1. **Given** two rows colliding on a merge index, **When** a store applies the collision, **Then** it keeps the survivor,
   gives each of its cells the newer of the two rows' values, and deletes the merged row as an ordinary delete.
2. **Given** rows of any synced table that refer to the merged row, **When** the merge is applied, **Then** they refer to
   the survivor, before the merged row is deleted.
3. **Given** a store that changed the merged row or added a reference to it before it learned of the merge, **When** the
   merge reaches it, **Then** it merges the two rows itself, so its newer cells and its references land on the
   survivor.
4. **Given** any order and batch boundaries in which the stores receive the two rows and each other's merges, **When**
   they have exchanged everything, **Then** every store holds the same survivor with the same cells.
5. **Given** a merge, **When** it is applied, **Then** no conflict is recorded.
6. **Given** a merged row's key, **When** a row is created under it after the merge, **Then** it is a new row on every
   store, and merges again only if it collides again.

---

### User Story 3 - A displaced unique value becomes a conflict, not a loss (Priority: P1)

Two devices give two different notes the same slug. After syncing, every device shows the note that took the slug last
with it, the other note without it, and one open conflict that names both notes and holds the displaced slug. The
application shows the conflict to its user, who gives the second note another slug and marks the conflict resolved;
every device then shows the new slug and no open conflict.

**Why this priority**: It replaces the silent loss of spec 004 and the endless hold of `NOT NULL` collisions with one
outcome the application can act on.

**Independent Test**: The collision of spec 004, User Story 1, ends on both stores with the same rows as there, plus one
identical open conflict holding the cleared values. Resolving it on one store removes it from the open conflicts of
both.

**Acceptance Scenarios**:

1. **Given** a collision on a `UNIQUE` index that is not a merge index, **When** the store holding the newer claim
   receives the older one, **Then** it clears the older claim as in spec 004 and, in the same transaction, records a
   conflict with the table, the index, the keys of both rows, and the cleared values with the HLCs and signatures they
   arrived with.
2. **Given** that clear and conflict, **When** another store receives them, **Then** it receives both or neither.
3. **Given** two stores that each detect the same collision, **When** they sync, **Then** every store holds one conflict
   for it, not two.
4. **Given** an open conflict, **When** the application marks it resolved on one store, **Then** it is no longer open on
   any store, and a store that detects the same collision later does not open it again.
5. **Given** a resolved conflict, **When** the same row later collides again on the same index, **Then** a new conflict
   is open.
6. **Given** the clear's store moved a value in two transactions (spec 004, User Story 2), **When** the transactions
   arrive in either order, **Then** no conflict is recorded.

---

### User Story 4 - The application learns of conflicts, table by table (Priority: P2)

haex-vault runs extensions that each own their tables. It must tell an extension about the conflicts of its own tables
and never about those of another extension. After every apply it learns which conflicts became open on this store, each
with its table, whether this store detected it or received it from another; it reads and resolves conflicts only for
tables it names.

**Why this priority**: Without it a consumer either polls the whole table or leaks one extension's displaced values to
another.

**Independent Test**: Record conflicts on two tables. An apply that brings both reports both, each with its table; a
read naming one table returns only that table's conflicts; resolving a conflict of a table not named is refused.

**Acceptance Scenarios**:

1. **Given** an apply that opens conflicts, by detecting them or by receiving them, **When** it returns, **Then** its
   report lists each newly open conflict with its table.
2. **Given** open conflicts on several tables, **When** a consumer reads conflicts naming a set of tables, **Then** it
   receives only the conflicts of those tables.
3. **Given** a request to resolve a conflict whose table is not among the tables named with it, **When** it is made,
   **Then** it is refused and nothing changes.
4. **Given** a read or resolve that names no tables, **When** it is made, **Then** it returns or changes nothing.

---

### User Story 5 - A collision without a resolution is refused up front (Priority: P2)

A developer declares `UNIQUE (name)` on a `NOT NULL` column of a synced table, without the `_merge` suffix. Setup refuses
the table and names the index, so the developer decides at design time whether the column is identity (into the key),
the same thing found later (`_merge`), or a unique value between distinct rows (nullable).

**Why this priority**: It turns the endless hold of today into a rule every developer, extensions included, meets once
at setup.

**Independent Test**: Setting up a table with a plain `UNIQUE` index whose columns are all `NOT NULL` fails with an
error naming table and index; the same index named `..._merge`, or with one nullable column, sets up.

**Acceptance Scenarios**:

1. **Given** a synced table with a `UNIQUE` index that is not its primary key, is not a merge index, and has only
   `NOT NULL` columns, **When** its triggers are set up or the store opens, **Then** setup is refused, naming the table
   and the index.
2. **Given** the same index named as a merge index, **When** the table is set up, **Then** setup succeeds.
3. **Given** a `UNIQUE` index with at least one nullable column, **When** the table is set up, **Then** setup succeeds.
4. **Given** a partial or an expression `UNIQUE` index on a synced table, merge index or not, **When** the table is set
   up, **Then** setup is refused, naming the table and the index.

---

### Edge Cases

- **A merge that moves a key.** A row whose key includes a reference to the merged row, such as a `(note_id, tag_id)`
  join row, gets the survivor's key when its reference is moved. If a row with that key already exists, the two are one
  row and merge cell by cell.
- **A merge across two merge indexes.** Rows that collide on two merge indexes at once merge once; the survivor is the
  same whichever index is resolved first.
- **A chain of merges.** A row merged into a row that is itself merged later ends in the final survivor; each merge is
  an ordinary merge of two rows.
- **A merge index with nullable columns.** `NULL`s never collide, so a row with `NULL` in the index merges with nothing.
- **A survivor deleted concurrently.** A merge that meets a delete of its survivor follows the delete and resurrection
  rules that apply to the survivor's cells; the merged row does not come back.
- **Equal claim HLCs.** As in spec 004, a collision on an index that is not a merge index, whose claims carry the same
  HLC, cannot be ordered; the group is held and visible in the held groups, and no conflict is recorded. A merge does
  not depend on claim HLCs (the key decides), so equal claims merge.
- **A late change to a merged row.** It follows the delete and resurrection rules of the merged row's delete. A store
  that still holds the merged row merges it itself when the delete arrives (scenario 3); a change newer than the
  delete brings the row back, and if it still collides, it merges again. A reference to the merged row that no store
  holding the merged row knows of behaves as a reference to any deleted row.
- **A key reused after a merge.** The merged row's key is an ordinary deleted key; a row created under it later is a new
  row on every store.
- **A conflict whose table is dropped.** Its conflicts stay readable by naming the table, and can be resolved.
- **Replay.** Receiving the older claim again after its clear opens no conflict: its cells are older than the clear.
- **A store without a signer of its own.** As in spec 004, it clears nothing, merges nothing, records no conflict; the
  collision goes to the apply policy.

## Requirements *(mandatory)*

### Functional Requirements

**Keys**

- **FR-001**: Setup of a synced table MUST accept a primary key of several columns and key columns that are foreign keys.
  It MUST keep refusing a table without a primary key and a key column that admits `NULL`.
- **FR-002**: The crate MUST ship, sign, verify and apply changes of a table with a composite key exactly as those of a
  table with a single-column key; every store MUST address a row by all of its key values.

**Setup rule for `UNIQUE` indexes**

- **FR-003**: Setup MUST refuse a synced table with a `UNIQUE` index that is not its primary key, is not a merge index,
  and whose columns are all `NOT NULL`, with an error naming the table and the index. It MUST likewise refuse a partial
  `UNIQUE` index (one with a `WHERE` clause) and a `UNIQUE` index over an expression, merge index or not: a `NULL` cannot
  be relied on to end a collision there (operator decision 2026-12-19, option A; a later feature may relax it). The
  checks MUST run where the key check runs today: at trigger setup and, for every synced table, on every open.

**Merge indexes**

- **FR-004**: When a remote write collides on a merge index after the in-call retries, the store MUST merge the two rows:
  the survivor is the row whose key is the smaller under one ordering of key values that every store computes alike; each
  cell of the survivor gets the newer of the two rows' values for that column; the merged row is then deleted as an
  ordinary delete of the merging store, through the delete log.
- **FR-005**: Before the merged row is deleted, the merge MUST move every reference to it, in any synced table whose
  foreign key declares it, to the survivor. The moved references and the delete MUST travel in one group. The delete
  MUST name the survivor, and a store that still holds the merged row when that delete reaches it MUST first merge the
  row into the survivor (its own newer cells and references included), then delete it.
- **FR-006**: The crate MUST keep no alias from a merged key to its survivor. A change to a merged row that arrives after
  the merge follows the delete and resurrection rules of that delete; a store that still holds the merged row when the
  delete reaches it merges the two itself (FR-005). A row created under a merged key after the merge is a new row.
- **FR-007**: A cell a merge moves to the survivor MUST keep the HLC it carried, so last-writer-wins orders it as before,
  and MUST be signed by the store that writes it and shipped again. A moved reference, a row whose key moves with a
  reference, and the delete of the merged row MUST be new writes of the merging store, stamped, signed and shipped by
  the next scan like the clear of spec 004.
- **FR-008**: A merge MUST NOT record a conflict.

**Conflicts**

- **FR-009**: When a collision on a `UNIQUE` index that is not a merge index is cleared (spec 004), the store MUST record a
  conflict in the same transaction as the clear: the table, the index, the key of the row that lost, the key of the row
  that kept the value, and each cleared value with the HLC and signature it carried.
- **FR-010**: The conflict and the clear MUST travel together: no store may apply one without the other.
- **FR-011**: The conflict MUST be a synced row of a table the crate owns, so every store holds the same conflicts; two
  stores recording the same collision MUST end with one conflict.
- **FR-012**: A consumer MUST be able to mark a conflict resolved. A resolved conflict MUST NOT be open on any store once
  the stores have synced, and a later detection of the same collision MUST NOT open it again; a new collision of the same
  row on the same index MUST open a new conflict.
- **FR-013**: Every read of conflicts and every resolve MUST name the tables it covers. A read MUST return only conflicts
  of those tables; a resolve of a conflict of another table MUST be refused without change.
- **FR-014**: The report of every apply call MUST list the conflicts that became open on this store during the call, each
  with its table, whether this store recorded them or received them.

**Unchanged and documentation**

- **FR-015**: Spec 004's rule MUST stay as it is for which claim wins, for the store holding the older claim (it holds
  until the clear arrives), for equal claim HLCs, and for a policy without a local signer. Spec 004's FR-005 and SC-003
  (collisions on all-`NOT NULL`, partial and expression indexes go to the apply policy) are superseded: such indexes no
  longer pass setup (FR-003).
- **FR-016**: The README MUST describe the three cases, the setup rule, merge indexes and the conflict table; MUST state
  that a row's key values travel as the crate ships them and that hiding them from a sync server is the transport's task;
  and MUST state that derived ids are no longer needed to key a row by a natural key.
- **FR-017**: The changelog MUST mark the change as breaking: setup newly refuses some tables (FR-003), and the setup
  errors for composite and foreign keys go away.

### Key Entities

- **Conflict**: table, index, key of the row that lost, key of the row that kept the value, the displaced values with
  their HLCs and signatures, and whether it is resolved. One per collision of one row on one index.
- **Merge index**: a `UNIQUE` index named `..._merge`; its collisions merge rows instead of opening conflicts.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: With a composite-key table, a merge index and a plain nullable `UNIQUE` index in its schema, the sync model
  converges and ends with nothing held in 100% of 1,000 scenarios for each of its four properties.
- **SC-002**: In the same runs, every value cleared by a collision is found in exactly one open or resolved conflict on
  every store: no displaced value is lost.
- **SC-003**: In the same runs, no row refers to a merged row once the stores have synced.
- **SC-004**: A table with a `UNIQUE` index that no rule of this feature can resolve (all columns `NOT NULL` without
  `_merge`, partial, or over an expression) cannot be set up: 0 such tables reach a state where a collision is held for
  good.
- **SC-005**: A consumer needs no code of its own to merge rows or to keep displaced values; it writes code only to show
  and resolve conflicts.

## Assumptions

- Keys travel as the crate ships them; the transport (in haex-vault, a separate spec) addresses rows by a keyed hash of
  the key and carries the key's values encrypted. The crate's signatures keep covering the real key values.
- Derived ids (spec 005) stay available; consumers that keyed tables by them may move to natural keys with a migration
  of their own. Removing them is out of scope.
- What a key change does (an `UPDATE` of a key column) is not changed by this feature.
- A conflict table owned by the crate is internal to the crate as its other tables are; a consumer that runs untrusted
  SQL keeps it out of reach as it does those. Telling each extension only about its own tables is the consumer's task,
  using the table every conflict names.
- Displaced values are copies of synced values and are as sensitive as the table they come from; the transport encrypts
  them like any other change.
- haex-vault has no production users yet; consumers migrate their schemas to the new setup rule before upgrading.
