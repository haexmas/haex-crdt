# Data model: Natural keys, merge indexes and a conflict table

The conflict table is crate-owned, created by a crate migration, and synced: it carries `haex_hlc_no_sync`,
`haex_column_hlcs_no_sync` and `haex_column_sigs_no_sync`, so `discover_crdt_tables` finds it and the triggers,
scanner and apply treat it like `haex_deleted_rows`. Its name does not end in `_no_sync`. A merge needs no table of its
own: it is cell moves, reference rewrites and a delete (research R4).

## `haex_deleted_rows` (migration `0008_merged_into`)

Gains one synced column, `merged_into TEXT` (nullable): the survivor's canonical row key when the delete removes a row a
merge absorbed, `NULL` for every other delete. A store that still holds the row when such a delete propagates merges it
into the survivor first (research R4).

## `haex_conflicts` (migration `0007_conflicts`)

| Column | Type | Written by | Meaning |
|---|---|---|---|
| `table_name` | TEXT NOT NULL, key | detection | table of the collision; the owner |
| `index_name` | TEXT NOT NULL, key | detection | the `UNIQUE` index |
| `loser_pks` | TEXT NOT NULL, key | detection | canonical row key of the row whose claim was cleared |
| `claim_hlc` | TEXT NOT NULL, key | detection | HLC of the displaced claim (newest HLC among its cells) |
| `claim_digest` | TEXT NOT NULL, key | detection | SHA-256 of canonical displaced-cell JSON; distinguishes snapshots that share the maximum HLC |
| `winner_pks` | TEXT NOT NULL | detection | canonical row key of the row that kept the value |
| `displaced` | TEXT NOT NULL | detection | JSON object: column → `{value, hlc, sig}` as the cell carried them |
| `resolved` | TEXT | resolve only | `NULL` while open; the resolving store's HLC once resolved |

Key: `PRIMARY KEY (table_name, index_name, loser_pks, claim_hlc, claim_digest)`.

**States**: open (`resolved IS NULL`) → resolved. No way back: detection never writes `resolved` (research R5). A new
collision of the same row on the same index has another claim digest, even when its maximum cell HLC is unchanged.

**Validation**: `table_name` and `index_name` are safe identifiers; `loser_pks` and `winner_pks` are canonical row keys
of `table_name`.

## Setup rule (no table)

A synced table is refused when one of its `UNIQUE` indexes other than the key is:

| Index | Outcome |
|---|---|
| plain, at least one nullable column | allowed; collisions clear and open a conflict |
| plain, all columns `NOT NULL`, name ends in `_merge` | allowed; collisions merge |
| plain, all columns `NOT NULL`, other name | refused, `reason`: no column can be cleared |
| plain, nullable columns, name ends in `_merge` | allowed; collisions merge, `NULL`s never collide |
| partial (`WHERE`) | refused |
| over an expression | refused |

## Changed report

- `ApplyReport::merged`: rows this apply merged away.
- `ApplyOutcome::conflicts`: `OpenedConflict { table_name, index_name, loser_pks, claim_hlc, claim_digest }` per conflict that became
  open on this store in the call.
