# Research: Renamed columns keep their values in sync

## R1: Keep the HLC, sign again

**Decision.** A renamed value keeps the HLC it had under the old name, and gets a new signature over the new column
name with that HLC.

**Rationale.** A rename is no write (spec, User Story 2). A store that ran the same migration holds the same value
with the same HLC, so the merge keeps it and nothing extra is sent. A store that asks for the rows (for example from
below a held group's HLC) gets the value under the new name and applies it by the usual rule. The signature must be
new, because its preimage contains the column name (spec 003); the HLC and the value it covers are unchanged.

**Alternatives.** _Stamp every renamed value with a new HLC_: every row of the table would be sent again and could
overwrite a newer edit another device made before it ran the migration. _Leave the old entries and fall back to them
by name_: the scanner and the verifier would need the history of every rename.

## R2: Where a rename is detected

**Decision.** In a schema-mode write, from the parsed `ALTER TABLE` operations (`SchemaChange::of`). In a consumer
migration, from each statement the migration engine parses before it runs it.

**Rationale.** Both places already parse the statement. Detecting a rename by comparing the columns before and after
cannot tell a rename from a drop plus an add; that comparison is what makes `apply_migrations` take a renamed column
for an added one today.

**Alternatives.** _Detect at open by comparing record keys with the table's columns_: an orphaned key may belong to a
dropped column, so the new name cannot be found. This is why stranded values from before the release are not repaired
(spec, Assumptions).

## R3: Order within the schema change

**Decision.** The records move right after the statement, before the triggers are set up again and before the
added-column baseline runs.

**Rationale.** The baseline sets entries only where none exists. Once the renamed column's entries exist, the baseline
leaves them, so FR-004 needs no special case. The savepoint of the schema change covers the move, so a failure rolls
it back with the rename (FR-006).

## R4: Columns pending in the same transaction

**Decision.** After a successful rename, the pending signing state renames the column in every pending row of that
table (`SigningState::rename_column`), in schema-mode writes and in migrations (through `BeforeCommit`).

**Rationale.** A column stamped before the rename is signed at commit by name. Under the old name, its value can no
longer be read. Schema statements take the full snapshot of spec 006, so a failed rename restores the pending state
unchanged.

## R5: Chains, swaps and letter case

**Decision.** Renames apply one statement at a time, in order: `a`→`b` then `b`→`c` moves the entry twice; a swap
through a temporary name works the same way. Entries are matched by the column name as SQLite reports it after the
rename; the old name is matched case-insensitively, as SQLite matches column names.

## R6: The primary key column

**Decision.** Out of scope. A rename of the key column changes every row's identity on the wire (the key's name is part
of the row key), not one column's records. It behaves as in 0.6.2.
