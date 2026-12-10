# Feature Specification: Linear statement cost in large write transactions

**Feature Branch**: `006-statement-signing-cost`

**Created**: 2026-12-10

**Status**: Draft

**Input**: Regression found while haex-vault adopts 0.6.1 (spec 118 there). Every statement of a write transaction
first copies all columns the transaction has stamped and not yet signed, so it can put them back if the statement
fails. A transaction with N statements therefore costs time in proportion to N². Make the cost of one statement
independent of how much the transaction wrote before it, while a failed statement still leaves exactly the pending
columns it found.

## Context

Since 0.6 (spec 003) the crate signs the columns of a write transaction at its commit. Until then, the transaction
keeps a list of the columns it has stamped and not yet signed. When a statement fails, the transaction may continue.
For example, a consumer catches a `UNIQUE` violation and writes the row another way. The list must then be what it was
before the failed statement, so that the commit signs exactly the columns the transaction really changed.

0.6.1 meets that requirement by copying the whole list before every statement. The copy grows with every row the
transaction writes, so each statement costs more than the one before it. The measurements:

| Workload                                                  | Measured                                   |
| --------------------------------------------------------- | ------------------------------------------ |
| One transaction, 3000 rows, each inserted and updated     | 0.45 s for the first 500 rows              |
|                                                           | 2.4 s for the last 500 rows                |
| Same rows, one transaction per row                        | about constant, 0.9 s per 500 transactions |
| haex-vault: first contacts run, 2000 contacts, one write  | 189 s, against a limit of 60 s             |

In the contacts run, the commit takes 1.7 s; the statements take the rest.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A bulk write takes time in proportion to its size (Priority: P1)

A consumer writes many rows in one transaction, for example an import of 2000 contacts or a first sync run. Each row
takes about as long as the first row did, however many rows the transaction already holds. Twice the rows take about
twice the time.

**Why this priority**: This is the regression. It makes haex-vault's acceptance check fail and makes large imports
unusable on a phone.

**Independent Test**: Write the same number of statements early and late in one large transaction and compare the
two times.

**Acceptance Scenarios**:

1. **Given** a transaction that has already written 2500 rows, **When** it writes 500 more, **Then** those 500 take
   no more than twice as long as the first 500 rows of the transaction did.
2. **Given** a transaction that writes 3000 rows, each inserted and then updated, **When** it commits, **Then** every
   column it stamped is signed, as before.

---

### User Story 2 - A failed statement leaves exactly what it found (Priority: P1)

A statement in a transaction fails, and the consumer continues the transaction. The columns the failed statement
stamped are not signed at commit. The columns that earlier statements stamped are signed as before.

**Why this priority**: The speed-up must not change what is signed. Without this guarantee, a commit could sign a
column the transaction did not change, or fail to sign one it did.

**Independent Test**: Make a statement fail partway, after it has stamped columns of new rows and new columns of rows
the transaction already touched. Continue, commit, and compare the signed columns with those of a transaction that
never ran the failed statement.

**Acceptance Scenarios**:

1. **Given** a transaction that has stamped some columns, **When** a following statement stamps further columns
   (new rows, new columns of rows already pending, a different HLC on a row already pending) and then fails, **Then**
   the pending columns are exactly those before the statement.
2. **Given** that failed statement, **When** the transaction continues and commits, **Then** the stored signatures
   equal those of the same transaction without the failed statement.
3. **Given** a schema statement (CREATE, ALTER, DROP of a synced table) that fails, **When** the transaction
   continues, **Then** the pending columns are those before the statement, as in 0.6.1.

### Edge Cases

- A statement fails before it has stamped anything: the pending columns are unchanged.
- A statement stamps a column of a row that an earlier statement made pending, with a different HLC, and then fails:
  the row keeps the HLC information it had before.
- A statement that renames a synced table moves its pending columns to the new name; if it then fails, they move back.
- A statement that drops a synced table and succeeds forgets the pending columns of that table, as in 0.6.1.
- Two failed statements in a row, and a successful statement between two failed ones: each failure undoes only its
  own statement.
- A transaction in which signing is immediate rather than deferred records nothing, and a failed statement there
  changes nothing.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The work the crate does for a statement, outside running it in SQLite, MUST NOT grow with the number of
  rows or columns the transaction stamped before that statement.
- **FR-002**: After a statement fails, the transaction's pending columns MUST equal those before the statement: the
  same rows, in the same order, with the same columns, primary keys and HLC information.
- **FR-003**: After a statement succeeds, its stamps MUST stay pending and be signed at commit, as in 0.6.1.
- **FR-004**: The guarantees of FR-002 and FR-003 MUST hold for ordinary writes, for guarded writes, and for schema
  statements, including a renamed table.
- **FR-005**: What is signed, the signature format, the public API and the stored data MUST NOT change. The fix is
  internal and ships as a patch release.

### Key Entities

- **Pending columns**: the columns a write transaction has stamped and not yet signed, kept per row with the row's
  table, key, primary key values and HLC information.
- **Statement mark**: what the transaction notes before a statement so that it can undo that statement's additions to
  the pending columns.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: In a transaction of 3000 rows, each inserted and then updated, the last 500 rows take at most twice as
  long as the first 500 rows (0.6.1: more than five times as long).
- **SC-002**: haex-vault's first contacts run with 2000 contacts finishes within its limit of 60 s in a debug build,
  on the machine where 0.6.1 took 189 s.
- **SC-003**: The existing test suite passes unchanged, including the tests of spec 003 for signing at commit.
- **SC-004**: The cost check of spec 003 (one transaction of 10,000 rows) is no slower than with 0.6.1.

## Assumptions

- Failed statements are rare compared with successful ones; undoing a failed statement may cost time in proportion
  to what that statement stamped.
- Schema statements are rare and already costly. They may keep their current undo, but a successful ordinary statement
  must never pay for it.
- The change ships as 0.6.2. haex-vault then pins tag v0.6.2 instead of v0.6.1.
