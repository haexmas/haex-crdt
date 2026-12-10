# Research: Linear statement cost in large write transactions

## R1: Where the time goes

**Finding**:

- In a debug build, one transaction of 3000 rows, each inserted and then updated, takes 0.45 s for its first 500 rows
  and 2.4 s for its last 500, so the time per statement grows linearly.
- The same rows written in one transaction each take a constant 0.9 s per 500 transactions.
- The commit of the large transaction takes 0.15 s.
- In haex-vault's first contacts run (2000 contacts, one write), the statements take 187 s and the commit 1.7 s.

**Cause**: `CrdtTransaction::run` (`src/database/write.rs:162`) calls `snapshot_signing()` before every statement. It
clones `SigningState`: the `Vec<PendingRow>` with every row's table, key, primary key values and columns, and the
`HashMap` index over them. The clone is O(pending rows), and it runs once per statement.

The signing at commit (`crdt/sign/commit.rs`) is linear: one read and one `UPDATE` per pending row. Recording a stamp
(`SigningState::record_stamp`) is O(1) per column through the index.

## R2: How to undo a failed statement cheaply

**Decision**: a statement journal in `SigningState`. It holds the row count at the start of the statement and an undo
entry for each change to a row that was pending before the statement. During a statement the state can change in only
three ways, all inside `record_stamp` / `record`:

1. a new row is appended (and indexed);
2. a column is appended to an existing row;
3. an existing row's HLC is set to `None`, because a column was stamped under another HLC.

Rows appended by the statement sit after the mark: cutting the `Vec` and removing their index entries undoes (1),
including any changes to those rows. (2) and (3) on rows before the mark are journaled. Undo is O(what the statement
stamped). Success drops the journal in O(1).

**Rationale**:

- Exact: the state after undo equals the state before, in order and content (FR-002). The unit tests compare it with a
  clone taken before the statement.
- Small: the change stays inside the type that owns the state; `write.rs` changes by a few lines.

**Alternatives considered**:

- _Do not undo at all_: the commit reads each pending row as it stands and skips rows that do not exist. A rolled-back
  stamp of a new row would be skipped. But a rolled-back stamp of a column of an existing row would be signed again,
  with a new signature over an unchanged value. It would also change the HLC information of a row. That breaks FR-002
  and makes a failed statement visible in the stored signatures. Rejected.
- _Copy-on-write (`Arc`) of the rows_: the first stamp after a snapshot still copies the whole `Vec`, so the cost per
  statement stays O(N). Rejected.
- _A persistent data structure_ (for example `im`): a new dependency for one internal list. Rejected.
- _SQLite savepoint around the bookkeeping_: the pending state is in memory, not in SQLite. Not applicable.

## R3: Schema statements

**Decision**: schema statements (`prepared.schema` is `Some`) keep `snapshot_signing` / `restore_signing`.

**Rationale**: a schema statement can rename a pending table (`rename_pending_table`). That rewrites table names and
rebuilds the index, and it can fail after that, in `resign_table_identity` or `schema::release`. The journal does not
model a rename. Schema statements are rare and already cost a scan of the schema, so the clone does not add a
quadratic term to bulk writes. FR-004 still holds, because the snapshot restores exactly.

## R4: Statements that drop a table

**Decision**: when a statement that is not a schema change drops a table and succeeds, the crate calls
`remove_pending_for_missing_tables` as before. `retain_tables` drops the journal, because it renumbers the rows.
`end_statement` on a missing journal does nothing.

## R5: Immediate signing and nesting

**Decision**:

- `begin_statement` sets a journal in either mode. In immediate mode nothing is recorded, so the journal stays empty.
- `CrdtTransaction::run` is not re-entered while a statement runs: it needs `&mut self`, and the closures it runs get
  only a `&Connection`. One journal at a time is therefore enough. `begin_statement` replaces any journal left over;
  none can be left, because every path of `run` ends or undoes it.

## R6: Measuring

**Decision**: an ignored test `tests/statement_cost.rs` writes 3000 rows (insert plus update) in one transaction and
compares the time of the first and the last 500. It asserts a ratio of at most 2, in release mode, run by hand like
`sign_cost.rs`. CI does not run it, because timing on shared runners is noisy.

The store-level and unit tests cover correctness in CI.
