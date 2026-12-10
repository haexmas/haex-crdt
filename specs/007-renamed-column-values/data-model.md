# Data Model: Renamed columns keep their values in sync

No table, column or migration is added. The change moves keys inside two existing per-row maps.

## Column record (existing)

Per synced row:

| Map                        | Key         | Value                                                         |
| -------------------------- | ----------- | ------------------------------------------------------------- |
| `haex_column_hlcs_no_sync` | column name | HLC of the column's last write                                |
| column signatures          | column name | signature over table, row key, column name, HLC and the value |

## The move (new)

For a rename of `old` to `new` on table `t`, for every row of `t` whose HLC map has an entry under `old`:

1. the HLC map gets `new` with that HLC, and loses `old`;
2. the signatures map loses `old` and gets `new` with a signature over (`t`, row key, `new`, HLC, value).

Rows without an entry under `old` are not touched. A rename of a CRDT metadata column stays refused.

## Pending signing state (existing, extended)

`SigningState` rows list their pending columns by name. `rename_column(t, old, new)` replaces `old` by `new` in every
row of `t` (and drops a duplicate if `new` is pending as well). It runs only after a successful rename.

## Life cycle

- Schema-mode write: statement → move (inside the schema savepoint) → triggers and baseline → release → pending rename.
- Consumer migration: statement → move → next statement … → `BeforeCommit` renames the pending columns → commit.
- Failure or rollback: the savepoint or transaction undoes the move; the pending state is restored from its snapshot.
