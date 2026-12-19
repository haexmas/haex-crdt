# Data model: Natural keys, merge indexes and a conflict table

Both tables are crate-owned, created by crate migrations, and synced: they carry `haex_hlc_no_sync`,
`haex_column_hlcs_no_sync` and `haex_column_sigs_no_sync`, so `discover_crdt_tables` finds them and the triggers,
scanner and apply treat them like `haex_deleted_rows`. Neither name ends in `_no_sync`.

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

## `haex_merged_rows` (migration `0008_merged_rows`)

| Column | Type | Meaning |
|---|---|---|
| `table_name` | TEXT NOT NULL, key | table of the merge |
| `merged_pks` | TEXT NOT NULL, key | canonical row key of the row that merged away |
| `survivor_pks` | TEXT NOT NULL | canonical row key of the row it merged into; always the smaller key |

Key: `PRIMARY KEY (table_name, merged_pks)`.

**Rules**: written once by the merging store; every store that holds it applies the fan-out of research R4 when it
arrives, and redirects later changes through it. Chains resolve to the last survivor. No cycles: a survivor's key is
always smaller.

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
