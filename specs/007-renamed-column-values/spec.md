# Feature Specification: Renamed columns keep their values in sync

**Feature Branch**: `007-renamed-column-values`

**Created**: 2026-12-10

**Status**: Draft

**Input**: Regression found while haex-vault adopts 0.6.2 (spec 118 there). After a statement renames a column of a
synced table, every existing row keeps the column's HLC and signature under the old column name. A value written
before the rename therefore never reaches a peer until someone writes it again, and its signature would no longer
verify, because a column signature covers the column name. Make a column rename carry each existing value's HLC and
signature to the new column name, in the same transaction as the rename.

## Context

A synced row records, per column, the HLC of the last write and a signature over table, row, column, HLC and value.
When another device asks for changes, the crate lists the columns of each row by these records. A column whose record
is missing is not listed.

A rename of a synced _table_ is handled since spec 003: its triggers are set up again and every value is signed again
under the new table name. An _added_ column gets a baseline record, so its default ships without beating a real edit.
A _renamed_ column gets nothing: the records stay under the old name, which no longer exists.

haex-vault runs extension migrations as schema-mode writes. An extension that renames a column in a new version loses,
on every peer that has not run the migration itself, the values its rows held before the rename. The same happens to
a consumer migration that renames a column when the crate runs it at open or through `apply_migrations`; there the
renamed column is even taken for an added one and gets the baseline HLC, so its value ships but loses against every
real write.

haex-vault's tests found it: a device that held a group of the older version for a fresh copy gets the row without
the renamed value (`a_value_written_before_a_rename_arrives_under_the_new_name`,
`a_value_held_before_a_rename_arrives_under_the_new_name_once_fetched_again`).

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A renamed column's values reach the other devices (Priority: P1)

A device runs a schema change that renames a column of a synced table, while other devices still hold rows without
that column or with an older value. When another device asks for the rows, it gets every value the column held before
the rename, under the new column name and with the time of its last real write.

**Why this priority**: This is the regression. Without it, data an extension stored is silently missing on other
devices after the extension renames a column.

**Independent Test**: On one store, write a row, rename one of its columns, and let a second store that has the new
schema ask for everything. The second store holds the value under the new name with the original HLC.

**Acceptance Scenarios**:

1. **Given** a synced table with rows whose column `tag` holds values, **When** a schema-mode write renames `tag` to
   `label` and a peer asks for all changes, **Then** the peer receives every row's `label` value with the HLC it had
   under `tag`.
2. **Given** that rename, **When** the peer verifies the received changes, **Then** every signature is valid.
3. **Given** a consumer migration that renames the column, run at open or through `apply_migrations`, **When** a peer
   asks for all changes, **Then** the outcome is the same as in scenarios 1 and 2.
4. **Given** a peer that holds an older group for a fresh copy because its schema already has the new name, **When**
   it asks again after the rename, **Then** the fresh copy carries the value under the new name.

---

### User Story 2 - A rename is not a new write (Priority: P1)

A rename moves a value; it does not change it. A peer that renamed the column itself, through the same migration,
already holds the same value with the same HLC, and keeps it. A real write on any device, older or newer than the
rename, wins or loses by its own time, as before.

**Why this priority**: A rename that stamped every value anew would overwrite edits other devices made in the
meantime, and would send every row of the table again.

**Independent Test**: Two stores run the same rename; one of them edits a renamed value before the rename, the other
after it. After both exchange changes, both hold the value with the newer real write.

**Acceptance Scenarios**:

1. **Given** two stores that both run the rename, **When** they exchange changes, **Then** no renamed value changes on
   either store and no value is sent only because of the rename.
2. **Given** a store that wrote `tag` after the other store's last write of it, **When** both rename and exchange,
   **Then** both hold that store's value.

### Edge Cases

- A row whose renamed column holds `NULL` or was never written: its record moves if it has one, and nothing is
  invented if it has none.
- A rename in the same transaction that wrote the column before it: the pending value is signed under the new name at
  commit.
- A rename that fails or whose transaction rolls back: every record stays under the old name.
- Two renames in one transaction (`a` to `b`, then `b` to `c`), and a swap through a temporary name: the records end
  under the final names.
- A rename of a column whose name differs from the record's key only by letter case: the record is found as SQLite
  finds the column.
- A table rename and a column rename in one transaction: both apply.
- A rename of a CRDT metadata column is refused, as before; so is a rename on a `_no_sync` table's metadata, which has
  none.
- A rename of the primary key column changes every row's identity on the wire, not one column's records. It is out
  of scope of this release and behaves as in 0.6.2.
- A migration that renames a column and adds another one: the renamed one keeps its record, the added one gets the
  baseline.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: When a statement renames a column of a synced table, the crate MUST move every row's record for that
  column (its HLC and its signature) to the new column name in the same transaction, and MUST sign the value again
  under the new name with the unchanged HLC.
- **FR-002**: FR-001 MUST hold for schema-mode writes, and for consumer migrations the crate runs at open or through
  `apply_migrations`.
- **FR-003**: A rename MUST NOT change any value's HLC, MUST NOT stamp rows that had no record, and MUST NOT add
  columns to the set of columns a store sends only because of the rename.
- **FR-004**: In a migration, a renamed column MUST NOT be treated as an added one (no baseline record for it).
- **FR-005**: Columns a transaction wrote before renaming them MUST be signed under their final name at commit.
- **FR-006**: A rename that fails or rolls back MUST leave every record as it was.
- **FR-007**: The signature format, the wire format and the public API MUST NOT change. The fix ships as a patch
  release.

### Key Entities

- **Column record**: per row and column, the HLC of the last write and the signature over table, row, column, HLC and
  value.
- **Column rename**: a schema statement that gives an existing column of a synced table a new name and keeps its
  values.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: After a rename of a column with 1000 written values, a peer that asks for everything receives all 1000
  values under the new name, each with its original HLC, and every signature verifies.
- **SC-002**: Two stores that run the same rename and then exchange changes send no value only because of the rename.
- **SC-003**: haex-vault's two rename tests of spec 118 pass against the release, without being ignored.
- **SC-004**: The existing test suite passes unchanged.

## Assumptions

- A rename runs inside one transaction with the rest of its schema change, as the crate already requires.
- Values a store holds under an old column name from a rename before this release stay as they are; they are repaired
  by a later write of the value. Repairing them at open is not part of this release: the old name cannot be told from
  a column that was dropped.
- haex-vault re-pins to the release and removes the `#[ignore]` of its two rename tests in its own spec 118.
