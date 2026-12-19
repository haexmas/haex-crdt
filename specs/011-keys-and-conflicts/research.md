# Research: Natural keys, merge indexes and a conflict table

## R1 Composite and foreign keys through the pipeline

**Decision**: Lift the two refusals in `check_primary_key` and change nothing else in scan, sign, verify and apply.

**Rationale**: The pipeline addresses rows by the canonical row key, a JSON object of all key columns in schema order
(`row_key_json`), and selects them with `build_pk_where_from_map`; both were written for composite keys before 0.6 and
still are (`delete_propagation` checks that a row key names exactly the key columns). The sync model covered composite
BLOB keys until commit 927c294 dropped the case together with the rule; it comes back. A foreign key in the key changes
nothing for the pipeline: a remote apply runs with foreign keys off.

**Alternatives**: Keep one id column and add a keyed hash in the crate. Rejected by the operator: hiding keys is the
transport's task.

## R2 Reading `UNIQUE` indexes once, for setup and apply

**Decision**: Draw `unique_indexes` out of `apply/unique.rs` into `crdt/unique_index.rs`, returning every `UNIQUE`
index that is not the key with: its columns and collations, which columns are nullable, whether it is partial
(`pragma_index_list.partial`), whether it has an expression column (`pragma_index_xinfo` row with `cid = -2`), and
whether its name ends in `_merge`. The setup rule and the apply path read the same description.

**Rationale**: Today the reader silently drops partial and expression indexes; setup needs to see them to refuse them,
and apply needs the merge flag.

**Note for consumers**: an inline `UNIQUE` (`slug TEXT UNIQUE`, `UNIQUE (a, b)` in the table) creates an index named
`sqlite_autoindex_<table>_<n>`, which can never end in `_merge`. A merge index is declared with
`CREATE UNIQUE INDEX <name>_merge ON ...`. The setup error says so.

## R3 Which claim wins, and which row survives

**Decision**: For a plain `UNIQUE` index, spec 004 stands: the newer claim keeps the value, the store holding the newer
claim clears. For a merge index, the survivor is the row whose canonical row key (`row_key_json`) is the smaller as a
byte string; any store holding both rows merges.

**Rationale**: The canonical row key is already identical on every store, because every signature covers it. Comparing
it as bytes needs no new ordering of SQLite values, and it does not depend on HLCs, so a store that sees the collision
first and one that sees it last agree. Survivors only ever point to smaller keys, so merge records form chains without
cycles.

**Alternatives**: The older claim survives. Rejected: two stores can see different claim HLCs for one row while its cells
are still on their way; the key never changes.

## R4 How a merge keeps last-writer-wins intact

**Decision**: A merge writes one merge record (a new write of the merging store, stamped and signed like the clear) and
then, on every store that holds the record, runs the same local fan-out:

1. each cell of the merged row goes to the survivor if it is newer than the survivor's cell, with its own HLC;
2. every value of a column whose foreign key points at the merged row is rewritten to the survivor, with its own HLC; a
   rewritten value that is part of a row's key moves that row to the new key, merging cell by cell with a row already
   there;
3. the merged row is removed locally, without a delete-log entry;
4. every rewritten or moved cell is signed by this store (`sign_stored_columns`), because its row key or value changed.

A change that arrives later is rewritten the same way before it is written: a row key naming a merged row is replaced by
its survivor (following chains), and a value of a foreign-key column naming a merged row is replaced too. The check uses a
snapshot of the merge records loaded once per apply, as `load_delete_shadow_map` does for deletes, and runs before the
delete shadow check.

A late change is verified against its row key and values as they arrived (preflight, before the transaction); the
rewrite comes after, and the rewritten cell is re-signed by this store under the HLC it carried.

A foreign key is rewritten as a whole: all `pragma_foreign_key_list` rows of one `id` together, `to` `NULL` meaning the
parent's key. A foreign key whose `to` columns are the merge index's own columns needs no rewrite: both rows hold equal
values there.

A merge record cannot apply on a store where the survivor row has not arrived yet (its cells travel under their own
HLCs, not with the record), nor on a store whose policy offers no `local_signer` (it could not sign the moved cells).
There the record's group goes to the apply policy as a constraint, `SignatureApplyPolicy` holds it, and the ordinary
retry applies it once the survivor is there. This reuses the hold of spec 002; nothing new waits elsewhere.

**Rationale**: Stamping moved cells with a new cell HLC would let an old value beat a newer write that another store made
to the survivor meanwhile (spec FR-007 was corrected for this). Preserve each moved or rewritten cell's HLC, but queue
it through the local write path under a new delivery HLC so peers receive it even when its original HLC predates their
scan position. Every store derives the same values from the same record and HLCs; the resend queue carries the moved
cells to peers that did not have them. Removing the merged row without a tombstone avoids the resurrection rules: a late
change cannot bring it back because it never reaches it.

**Alternatives**: The merging store ships all moved cells as its own writes with new HLCs. Rejected: breaks LWW, and every
store that merges would ship the same cells again.

## R5 Conflict identity and "resolved stays resolved"

**Decision**: A conflict row is keyed by `(table_name, index_name, loser_pks, claim_hlc, claim_digest)`, where `claim_hlc` is the HLC of
the displaced claim and `claim_digest` is the SHA-256 digest of its canonical displaced-cell JSON. Detection writes every column except `resolved` and stamps only those; `resolved` is written only by
a resolve. A conflict is open while `resolved` is `NULL`.

**Rationale**: The maximum cell HLC alone does not identify a composite claim: stores may have different older values
for another indexed cell while sharing the same newest cell HLC. Hashing the canonical displaced cells keeps those
histories distinct. Two stores detecting the same displaced claim compute the same digest and converge on one row (FR-011). Because detection never writes
`resolved`, a late detection cannot reopen it (FR-012), however new its stamp. A distinct displaced snapshot gets a distinct digest
and therefore a separate conflict row. Using a composite key here is the first use of FR-001 by the crate itself.

**Alternatives**: Deleting a conflict on resolve. Rejected: a later detection with a newer stamp would insert it again.

## R6 Clear and conflict travel as one group

**Decision**: The conflict row's cells are stamped with the clear's stamp and queued under the clear's delivery HLC. A later clear of the same losing row re-stamps its earlier conflict rows under the newer clear's stamp and delivery HLC too, because the resend queue holds only the latest value of each column.

**Rationale**: `paginate_changes` and the hold machinery treat all changes of one transaction HLC as one group, applied or
held whole. Sharing it gives FR-010; re-stamping earlier conflicts preserves that grouping if another local clear would
otherwise replace the queued clear before a scan.

## R7 Telling the consumer which conflicts opened

**Decision**: `ApplyOutcome` gains `conflicts: Vec<OpenedConflict>` (table, index, loser key, claim HLC). An entry is added
when this apply creates a conflict row whose `resolved` is `NULL` at the end of the call, by detection or by receiving it.
Held groups that are released later report through `GroupOutcome` the same way.

**Rationale**: Only one store detects a collision; the others learn of it by receiving the row, and must report it too so
that, for example, haex-vault can notify the owning extension on every device. `ApplyReport` stays counters only.

## R8 Reading and resolving

**Decision**: `Database::conflicts(tables: &[&str]) -> Vec<Conflict>` returns the open conflicts of the named tables;
`Database::resolve_conflict(tables: &[&str], key: &ConflictKey)` sets `resolved` through the crate's own triggered write,
and fails with a new error when the key's table is not among `tables`. An empty `tables` returns nothing and changes
nothing.

**Rationale**: The filter is mandatory in the signature, so a consumer cannot forget it; the crate stays unaware of who
owns which table. The caller is the authorization boundary and must not grant a reused table name to a new owner while
old conflict history remains. The guard's `is_crate_table` list gains both new tables, so a consumer's guarded SQL cannot
read or write them directly.

## R9 Setup rule

**Decision**: A new check beside `check_primary_key`, run at the same two places, refuses a synced table with a `UNIQUE`
index that is (a) partial, (b) over an expression, or (c) not `_merge` and with all columns `NOT NULL`. One new variant
`CrdtSetupError::UniqueIndexUnresolvable { table_name, index_name, reason }`. `PrimaryKeyComposite` and
`PrimaryKeyForeignKey` are removed. Both checks move to `crdt/trigger/key_rules.rs`, since `trigger/mod.rs` is near the
500-line limit.

## R10 Delivery in slices

**Decision**: Order the work so each slice is green on its own: setup rules and composite keys (US1, US5), then the
conflict table with report and API (US3, US4), then merges (US2). The tasks follow this order; each slice can go in its
own pull request on this branch.

**Rationale**: The merge is the largest and riskiest part; the first two slices already remove the endless holds and the
data loss.
