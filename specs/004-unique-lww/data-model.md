# Data model: Concurrent UNIQUE claims converge by LWW

No table, column or migration is added. The feature works on the consumer
tables' own columns and the crate's existing per-row metadata
(`haex_hlc_no_sync`, `haex_column_hlcs_no_sync`, the signature column).
The entities below exist only for the duration of one apply call.

## Eligible UNIQUE index

| Field | Source | Rule |
|---|---|---|
| columns | `pragma_index_info` | every column of the index, in index order |
| nullable | `pragma_table_info.notnull = 0` | the subset that can be cleared |

Eligible: `unique = 1`, `origin <> 'pk'`, `partial = 0`, no expression
column. An index with empty `nullable` is found but never cleared (FR-005).

## Claim

| Field | Rule |
|---|---|
| values | per index column: the staged value if the group writes it, else the stored value if the row exists, else `NULL` |
| claim HLC | newest of the HLCs of those cells: the staged change's HLC, else the stored cell's shipped HLC |

No claim if any value is `NULL` (`NULL`s never collide) or no cell has an
HLC.

## Holder

The other row (`NOT` the incoming row's primary key) whose values in the
index's columns equal the claim's values. Its claim HLC is the newest
`shipped_hlc` of those columns. A holder without any HLC counts as older
than nothing: the incoming claim is held, not cleared (research R3).

## Clear

| Field | Rule |
|---|---|
| columns | the union of the nullable columns of every index resolved for the row |
| newest seen | the newest claim HLC on either side of every resolved collision |
| stamp | one HLC of this store from `timestamp_after_and_persist(newest seen)`, written into `haex_column_hlcs_no_sync` for each cleared column and as the row HLC if newer |
| signature | each cleared column signed by `ApplyPolicy::local_signer` over its `NULL` and its stamp; no signer, no clear |
| effect | the table is marked dirty; the next scan ships the cleared columns as local changes |

## State transitions of a refused write

```text
refused (UNIQUE, after retry rounds)
  ├─ no eligible index with a holder ──────────────► policy (spec 002: held)
  ├─ index without nullable column ────────────────► policy
  ├─ incoming claim newer or holder without HLC ───► policy
  └─ holder newer, nullable columns
       → staged nullable index columns set to NULL
       → attempt again
           ├─ written ──► clear stamped, unique_cleared += columns
           ├─ refused (UNIQUE) ─► next round (≤ 16) ─► … ─► policy
           └─ refused (other kind) ─────────────────► policy
```

## Report

`ApplyReport::unique_cleared`: cells set to `NULL` by clears in the call
(sum of `columns` over every stamped clear).
