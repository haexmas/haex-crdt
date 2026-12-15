# Feature Specification: Write statements cost what they did before signing

**Feature Branch**: `009-write-statement-cost`

**Created**: 2026-12-13

**Status**: Draft

**Input**: Found after haex-vault moved to 0.6 (spec 118 there): a bulk write in one transaction is several times
slower than with the version haex-vault used before. Do the repeated work of a write transaction once per distinct
statement, make storing the signatures cheaper, and spread the signing of a large commit over the cores, without
changing what a transaction writes, stamps or signs.

## Context

Spec 006 removed the cost that grew with the size of the transaction. What remains is a fixed cost per statement and
per signed column that is much higher than before 0.6. Measured on one machine in a release build, with one
transaction that writes 2000 contact-like records (per record: one `SELECT` by id, one `INSERT` of 8 columns, three
`INSERT`s of 5 columns):

| Version                                                         | Time   |
| --------------------------------------------------------------- | ------ |
| The version haex-vault used before 0.6 (no signatures)          | 0.34 s |
| 0.6.5, signer that costs nothing                                | 0.70 s |
| 0.6.5, Ed25519 signer (what haex-vault uses)                    | 1.21 s |
| haex-vault, first contacts run with 2000 contacts, debug build  | 37 s, against 22 to 24 s before 0.6 |

A profile of 0.6.5 with the signer that costs nothing shows where the time goes:

- About a third: the database compiles every statement anew. Since 0.6 each `INSERT` into a synced table also
  compiles the larger CRDT triggers; that alone is about a fifth.
- About a fifth: every statement is parsed and rewritten anew, also when the transaction ran the same statement before.
- Every write reads the transaction's HLC and stores it again, although it is fixed for the whole transaction.
- About a quarter: preparing and storing the signatures at commit, without the signing itself; half of that is
  storing them.

The Ed25519 signer costs about 13 µs per column, 0.5 s for the 38,000 columns of the workload. The commit signs them
one after the other on one core.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A repeated statement costs only its execution (Priority: P1)

A consumer writes many rows in one transaction with the same few statements and different parameters, for example an
import of 2000 contacts or a sync run. After the first run of a statement, every further run of it in the same
transaction costs only what the database needs to execute it, plus the checks the crate makes for each call.

**Why this priority**: This is most of the regression with a cheap signer, and it hits every consumer and every
platform.

**Independent Test**: Run the workload above with a signer that costs nothing, before and after the change, and
compare the times. Compare the stored rows, stamps and signatures of both runs.

**Acceptance Scenarios**:

1. **Given** a transaction that runs the same `INSERT` 2000 times with different parameters, **When** it commits,
   **Then** the stored rows, stamps and pending columns are those of 0.6.5, and the time is close to that of the
   version before 0.6 (SC-001).
2. **Given** a transaction that runs a statement, then changes the schema of a synced table (adds a column, renames
   it, renames the table), **When** it runs the same statement text again, **Then** the statement is checked and
   rewritten against the new schema, exactly as 0.6.5 would.
3. **Given** a statement the crate refuses (a write to a CRDT meta column, an update of a primary key), **When** the
   transaction runs it a second time, **Then** it is refused again with the same error.
4. **Given** a statement whose parameters exceed the transaction's size limit on its third run, **When** it runs,
   **Then** it fails with the size error as in 0.6.5, although its text was seen before.

---

### User Story 2 - A large commit signs on all cores (Priority: P1)

A consumer commits a transaction that stamped many columns. The signer's cost is spread over the cores of the device,
so the commit takes a fraction of the time it takes on one core. A provider that signs in batches itself keeps
receiving all columns at once, in order, as before.

**Why this priority**: With a real signer this is the largest single cost left, and it grows with every column.

**Independent Test**: Run the workload with the Ed25519 signer on a machine with at least four cores and compare the
time of the commit with 0.6.5. Compare the stored signatures byte for byte.

**Acceptance Scenarios**:

1. **Given** a commit of 38,000 stamped columns and a provider that signs one column at a time, **When** it commits,
   **Then** the signing uses several cores, and every column carries the same signature as with 0.6.5.
2. **Given** a commit of a few columns, **When** it commits, **Then** it signs on the calling thread and is not
   slower than with 0.6.5.
3. **Given** a provider that fails for one column, **When** the commit signs, **Then** the commit fails with that
   provider's error and nothing of the transaction is stored, as in 0.6.5.
4. **Given** a provider that implements its own batch signing, **When** the commit signs, **Then** it is called once
   with all preimages in commit order, as in 0.6.5.

---

### User Story 3 - Storing the signatures costs little per column (Priority: P2)

At commit, the crate stores the signature of every column. That bookkeeping costs a small, fixed amount per column,
no longer comparable to the cost of the write that stamped it.

**Why this priority**: It is a quarter of the remaining time with a cheap signer, but it only matters once the larger
costs of User Stories 1 and 2 are gone.

**Independent Test**: Measure the commit of the workload with a signer that costs nothing, before and after the
change; compare the stored signatures.

**Acceptance Scenarios**:

1. **Given** a commit of 38,000 stamped columns and a signer that costs nothing, **When** it commits, **Then** it
   stores the signatures in at most 70 % of the time 0.6.5 takes, and the stored signatures are the same.

### Edge Cases

- The same statement with different spacing or letter case is a different text; it is treated as a new statement
  (correct, only not reused).
- A statement fails in the database, for example on a `UNIQUE` constraint: its run is undone as spec 006 requires,
  and a later run of the same text in the transaction is reused normally.
- A schema statement that fails leaves the schema as it was; what was reused before it remains valid or is rebuilt,
  and either way the next statement behaves as in 0.6.5.
- A schema statement is never reused: each run is checked and rewritten anew.
- A guarded write whose statement is interrupted aborts the transaction as before; nothing reused outlives it.
- A transaction in local mode and one in normal mode rewrite the same text differently; nothing is shared between
  them.
- A transaction that only reads stores no HLC, as before.
- Writes to tables that are not synced (ending in `_no_sync`) behave as before.
- Many small transactions, each with one row: each costs no more than with 0.6.5 (SC-005).
- A commit with no stamped column signs nothing and starts no thread.
- A device with one core signs on the calling thread.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: Within one transaction, a statement whose text the transaction ran before MUST NOT be parsed and
  rewritten again, unless the schema changed since that run or the transaction already keeps its bound of statement
  text (4 MiB, so that many distinct texts cannot hold unbounded memory).
- **FR-002**: Within one transaction, the database MUST NOT compile a rewritten statement again that it compiled
  before, unless the schema changed since, a guard was installed since (installing one expires every compiled
  statement), or the connection's statement cache (64 statements) dropped it.
- **FR-003**: Every call MUST still make the checks that depend on the call: the size limit with this call's
  parameters, the guard window and its interrupt, the undo of a failed statement's pending columns (spec 006), and the
  refusal of a statement the crate does not allow, with the same error as 0.6.5.
- **FR-004**: Any schema change in the transaction (create, alter, rename or drop of a table, including a guarded
  write in schema mode and a verbatim row copy) MUST make every later statement be checked and rewritten against the
  new schema.
- **FR-005**: A write transaction MUST read and store its HLC once, before its first write, instead of at every
  write. Every stamp of the transaction MUST carry that HLC, as in 0.6.5.
- **FR-006**: When a commit has many columns to sign and the device more than one core, the default batch signing
  MUST sign them on several threads, with at most as many threads as the device has cores. The signatures MUST be in
  commit order. Below a threshold the commit MUST sign on the calling thread. The first provider error MUST fail the
  commit as in 0.6.5.
- **FR-007**: A provider that implements its own batch signing MUST keep being called once per commit with all
  preimages in commit order.
- **FR-008**: Storing the signatures at commit MUST cost at most 70 % per column of what it costs in 0.6.5. (Amended
  after measurement, research R5: half was the target; what remains is SQLite's own `UPDATE` of each signed row, which
  FR-009 keeps.)
- **FR-009**: For the same transaction and the same deterministic signer, the stored rows, stamps, HLCs, signatures
  and errors MUST equal those of 0.6.5. The wire format, the stored data and the public API MUST NOT change.
- **FR-010**: The documentation of the batch signing MUST state that the default calls the provider from several
  threads at once.

### Key Entities

- **Reused statement**: what a transaction keeps for a statement text it ran before: the checked and rewritten
  statement and its compiled form. It lives no longer than the transaction and is discarded on a schema change.
- **Transaction HLC**: the timestamp every stamp of one write transaction carries; read and stored once per
  transaction.
- **Batch signing**: the signing of all columns a commit stamped, in commit order, by the provider; by default spread
  over several threads.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: The workload above, with a signer that costs nothing, takes at most 0.45 s on the machine of the
  measurements, against 0.70 s with 0.6.5 and 0.34 s before 0.6.
- **SC-002**: The workload with the Ed25519 signer takes at most half of the 1.21 s of 0.6.5 on that machine, which has
  more than four cores.
- **SC-003**: For the workload, a deterministic signer gives byte-identical stored signatures before and after the
  change.
- **SC-004**: The existing test suite passes unchanged, including the cost checks of specs 003 and 006.
- **SC-005**: 2000 transactions of one row each take no longer than with 0.6.5.
- **SC-006**: haex-vault's first contacts run with 2000 contacts, debug build, takes at most 10 % longer than with the
  version before 0.6, measured back to back on the same machine.

## Assumptions

- Reuse lasts one transaction. Reuse across transactions is out of scope: the rewritten statement carries the
  transaction's HLC, so its text differs from one transaction to the next.
- The signing provider is safe to call from several threads at once: the trait already requires it to be shareable
  between threads. A provider that is not can implement its own batch signing.
- The threshold below which the commit signs on one thread is a fixed number of columns chosen from measurements, not
  a setting.
- Reads in a write transaction (`SELECT`) are parsed too and are reused like writes.
- The applying of remote changes, which writes through its own path, is out of scope.
- The release version follows the repository's release tooling; the changelog names the concurrent default of the
  batch signing. haex-vault then pins the new tag.
