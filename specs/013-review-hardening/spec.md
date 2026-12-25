# Feature Specification: Harden sync, signing and guarded SQL

**Feature Branch**: `013-review-hardening`

**Created**: 2026-12-24

**Input**: Repair the defects a review of the whole 0.9.1 code base confirmed, each with a test that fails on 0.9.1.

## User Scenarios & Testing

### User Story 1 - Only a store's own writes carry its signature (Priority: P1)

A less trusted caller must not obtain signatures or switch stamping off, and a relay must not
change a signed value.

**Independent test and acceptance scenarios**

1. Guarded SQL that names a common table expression like a CRDT trigger is refused when it calls
   the signing function, on reads and on writes.
2. Guarded SQL cannot create, index, shadow or drop anything on the crate's bookkeeping tables,
   nor leave a trigger behind that writes them.
3. A signed text that a relay resends as a BLOB, as a value or in the row key, is refused.

### User Story 2 - One change never stops sync (Priority: P1)

A single row or malformed entry must not make every later apply fail.

**Independent test and acceptance scenarios**

1. Two stores create the same contact with the same phone number. After both exchange changes the
   contacts and the phone numbers are merged and both stores are equal.
2. A delete naming an incomplete surviving key is an ordinary delete; the rest of the batch applies.
3. A REAL value verifies after it was stored or sent as JSON.

### User Story 3 - A store keeps and ships what it holds (Priority: P1)

**Independent test and acceptance scenarios**

1. A tampered reply to a refetch leaves the held original in place.
2. A pull that breaks off before the first page asks for the refused group again.
3. A statement that fails but leaves rows behind commits no unsigned value.
4. A row moved to another key by a merge keeps its device-local values and its referrers.
5. A row written before column clocks existed is compared by its row clock.

### User Story 4 - Schema changes keep syncing (Priority: P2)

**Independent test and acceptance scenarios**

1. A migration drops a synced column, on an existing store as on a new one.
2. A column a migration adds and fills on open reaches a new store.
3. A column added again under a dropped name ships values that verify.
4. A renamed column keeps its queued resends.

### Edge Cases

Both arrival orders, repeated batches, identifiers in another letter case, names ending in
`_no_sync`, values that are numerically equal but of another type, and several key moves of one
row in one merge.

## Requirements

### Functional Requirements

- **FR-001** Refuse the signing function in every read, and refuse caller SQL that binds a name
  with the reserved trigger prefix.
- **FR-002** Refuse guarded SQL that creates or drops an object on a crate table or under its
  name, and a guarded trigger whose body writes a crate table or uses the signing function.
- **FR-003** Verify signatures in the current format only. This ends the exception of spec 003 for
  the untyped BLOB format, which no release since 0.5.0 writes.
- **FR-004** Resolve UNIQUE collisions caused by a merge's own writes with the rules of specs 004
  and 011, equally on every store. In a store, a collision no rule covers holds the group and never
  fails the batch; a consumer's own apply policy may still skip the row or abort.
- **FR-005** Refuse at setup a UNIQUE index over a generated column, which can never be resolved.
- **FR-006** Follow every move of a key within one merge, keep device-local values of a moved row,
  and choose the surviving entry in clock order. Treat an incomplete surviving key as absent.
- **FR-007** Match remote table names exactly.
- **FR-008** Compare a row without column clocks by its row clock, and keep that clock for the
  columns a change does not touch.
- **FR-009** Report the values a peer sent to the constraint hook.
- **FR-010** Remove a held group only after a valid replacement or a complete pull without one;
  keep a refused group's request across interrupted pulls; let a refused copy of a held group
  still block its scope; refuse every later group of an origin behind a refused one.
- **FR-011** Sign every value a transaction leaves behind, also after a failed statement.
- **FR-012** Stamp and sign a value whose type changes although it compares equal.
- **FR-013** Decide what an upsert or update stamps from the stored column names. Writes to
  device-local columns alone stamp nothing.
- **FR-014** Let migrations drop synced columns, remove the records of a dropped column, give
  columns added on open the baseline, and carry queued resends through a column rename.
- **FR-015** Preserve REAL values exactly through JSON.
- **FR-016** Report every table a statement reads or writes in the table-name helpers.
- **FR-017** Release the connection after a panic in a raw connection callback.
- **FR-018** Align README and crate documentation with the shipped version and behaviour.

## Success Criteria

- **SC-001** Every confirmed defect in scope has a test that fails on 0.9.1 and passes now.
- **SC-002** All existing tests, the sync model and the convergence runs pass.
- **SC-003** The API and schema changes that affect consumers are marked as breaking.

## Assumptions and scope

Consumers migrate unsupported schemas before upgrading, as for 0.9. Stores that already lost a
baseline or hold a stale signature are not repaired.

These confirmed defects need a decision on sync semantics first and are out of scope:

- Which clock a migration's UPDATE of an existing column carries.
- How a delete recorded before a table rename reaches the renamed table.
- Whether a store that serves peers from its tables forwards resent values.
- Whether cells of an unknown signer may join a held group of a trusted one.
- The sign of a zero in a column without a type.
- Which clock a reference rewritten by a merge carries. It gets a new one, so when a store merges
  before a colliding row arrives, the older claim can win. All stores still agree on the winner.
- What becomes of held changes for a column a migration drops. They stay held and block their scope,
  and can apply to a column added again under the same name.
