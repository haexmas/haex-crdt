# Feature Specification: Derived row keys

**Feature Branch**: `005-derived-ids`

**Created**: 2026-12-09

**Status**: Draft

**Input**: Operator decision (2026-12-09), while haex-vault adopts 0.6: a synced table's key is one id column, and a
row that every store creates under the same natural key gets an id derived from that natural key, a name-based UUID
(version 5). Migrations are plain SQL and SQLite cannot compute such a UUID, so the crate offers the function, in SQL
and in Rust ("A").

## Context

Since 0.6 a synced table has a primary key of exactly one column. That column is `NOT NULL` and is not a foreign key.
Natural keys move to `UNIQUE` indexes, and primary keys hold an id and never user data, because they travel
unencrypted.

Some rows exist once per natural key and may be created by more than one store, for example a setting that every
device may write, or a detail row that belongs to exactly one entry. A random id breaks such a row. Two stores that
create it concurrently give it two ids. The `UNIQUE` index of the natural key then rejects one of the two rows. Its
columns are `NOT NULL`, so the last-writer-wins rule of spec 004 cannot clear them, and the group stays held on both
stores. The two stores never converge.

An id derived from the natural key avoids this. Every store computes the same id for the same natural key, so the two
writes reach the same row and merge cell by cell. A consumer needs that id in two places:

1. **In a migration**, to give rows that already exist their id when a table is re-keyed. Migrations are SQL, and
   SQLite has no hash function.
2. **At run time**, to set the id of a row it inserts, in Rust or in SQL.

Both places must compute the same id for the same values, on every store and every platform.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A migration gives existing rows their derived id (Priority: P1)

A consumer re-keys a table whose key was `(device, name)`. Its migration creates the new table with an `id` column,
copies the rows, and computes each row's `id` from `device` and `name` with the crate's SQL function. Every store that
runs the migration gives the same row the same id.

**Why this priority**: Without it, a consumer cannot re-key a table with existing rows to a derived id at all, because
the crate checks the key rule right after the migrations on open.

**Independent Test**: Run a migration that fills an `id` column with the SQL function in two stores holding the same
rows, and compare the ids.

**Acceptance Scenarios**:

1. **Given** the same row in two stores, **When** both run the same migration, **Then** both give it the same id.
2. **Given** two rows whose natural keys differ, **When** the migration runs, **Then** their ids differ.

---

### User Story 2 - Run time computes the id that the migration computed (Priority: P1)

A consumer inserts a row at run time. It computes the id with the crate's Rust function, or with the SQL function in
its statement, and gets exactly the id the migration would have given that row.

**Why this priority**: A row inserted after the migration must land on the same row as the one another store
migrated or inserted. Otherwise the two collide on the `UNIQUE` index of the natural key.

**Independent Test**: For values of every SQLite type, the Rust function and the SQL function return the same id.

**Acceptance Scenarios**:

1. **Given** the same namespace and values, **When** the id is computed in Rust and in SQL, **Then** both are equal.
2. **Given** two stores that insert the same natural key concurrently with derived ids, **When** they sync, **Then**
   both hold one row, and no group is held.

### Edge Cases

- **Types matter.** The text `'1'` and the integer `1` are different values and give different ids, as they are
  different keys in SQLite.
- **BLOB values** (for example a key id or a public key) are part of the natural key like any other value.
- **Value boundaries.** `('ab', 'c')` and `('a', 'bc')` give different ids.
- **The namespace** separates the ids of different tables or purposes. The same values under two namespaces give two
  ids.
- **A malformed namespace** or a call without values is an error, not an id.
- **`NULL`** is a value of its own. A natural key in a `UNIQUE` index is `NOT NULL` anyway.
- **A REAL that JSON cannot carry** (NaN, infinity) is an error, as it is everywhere in the crate.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The crate MUST offer a SQL function that returns the derived id of a namespace and one or more values,
  on every connection it opens, including while migrations run.
- **FR-002**: The crate MUST offer a Rust function that returns the same id for the same namespace and values.
- **FR-003**: The id MUST be a name-based UUID, version 5 (RFC 9562), of the namespace and a canonical spelling of the
  values. The spelling MUST tell the values, their types and their boundaries apart. It MUST spell a value the way the
  crate spells it everywhere else.
- **FR-004**: The id MUST depend only on the namespace and the values: equal on every store, platform and call.
- **FR-005**: The SQL function MUST be deterministic, so that SQLite may use it in an index, a generated column or a
  `CHECK`.
- **FR-006**: A malformed namespace, a call without values and a value the crate cannot spell MUST be an error.
- **FR-007**: The README MUST describe when to derive an id, with the re-keying of a table as its example.
- **FR-008**: A table that a migration creates or rebuilds, and fills with rows that keep their HLCs, MUST have every
  value whose stored signature does not verify signed again on that open, under its HLC, and queued for resend. A
  value whose copied signature still verifies (a rebuild that keeps the table and the key) MUST stay as it is. A value
  that has no HLC of its own, such as a former key column, MUST be given its row's HLC first, so that a scan ships it
  and a store without the row can create it (found in review). A resend entry left from before the rebuild MUST move
  to the new delivery stamp. Found
  while writing the re-keying test: such values were left unsigned, because the upgrade pass runs only once and the
  rename handling only sees triggers that a rename carried along.

### Key Entities

- **Namespace**: a UUID that the consumer chooses per table or purpose.
- **Derived id**: the UUID of a namespace and a natural key.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: For values of every SQLite type, alone and combined, the SQL and the Rust function return the same id.
- **SC-002**: Fixed test vectors pin the id, so that any change of the spelling or the algorithm fails a test.
- **SC-003**: Two stores that create the same row concurrently with a derived id converge without holding a group.
- **SC-004**: Every value of a re-keyed table verifies after the open that ran the migration.

## Assumptions

- **Version 5 is enough.** SHA-1 serves only as a stable hash here, not as protection. The id keeps the natural key
  out of plain text, but whoever can guess a natural key can check the guess against the id. A natural key that must
  stay secret even from that does not belong in a derived id.
- **Additive release.** The functions are new and change nothing that exists, so the release is a patch, 0.6.1.
- **The consumer chooses the namespace** and keeps it fixed for good. A different namespace gives different ids.
