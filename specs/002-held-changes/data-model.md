# Data model: Held changes

Crate-owned bookkeeping, created by crate migrations, never synced (`_no_sync`).
Decisions in [research.md](research.md).

## `haex_crdt_held_groups_no_sync` (migration `0003_held_groups`)

One row per held transaction group.

| Column | Type | Rule |
|---|---|---|
| `id` | INTEGER PRIMARY KEY | |
| `origin` | TEXT NOT NULL | `hlc_origin(hlc)`, hyphenated UUID (R1) |
| `hlc` | TEXT NOT NULL | the group's HLC |
| `scope` | TEXT NULL | from `HoldPolicy::scope`; NULL is the unscoped bucket |
| `reason` | TEXT NOT NULL | one of the reasons below |
| `detail` | TEXT NULL | table or column for schema reasons, constraint kind, or the policy's own reason text |
| `refetch` | INTEGER NOT NULL DEFAULT 0 | 1 when marked for a fresh copy (FR-016) |
| `received` | INTEGER NOT NULL DEFAULT 0 | 1 when a replacement arrived during the current pull |
| `bytes` | INTEGER NOT NULL | serialized size of `changes` (R7) |
| `changes` | BLOB NOT NULL | JSON array of `ColumnChange`, in batch order |
| `held_at` | INTEGER NOT NULL | milliseconds since the Unix epoch when first held; for listing only |

- `UNIQUE (origin, hlc)`: a group is held once (FR-006). A fresh copy of a
  group with `refetch = 1` replaces `changes`, `bytes`, `reason` and
  `detail`; if held again, its refetch decision applies to the new copy.
- `begin_pull` clears `received`; a group stored from an incoming batch sets
  it. `finish_pull` removes a refetch-marked group passed by the origin only
  when no replacement arrived; a replacement held for refetch remains stored.
- Index `(scope, hlc)`: retry order per scope and the `AfterHeld` check.

**Reasons**: `missing_table`, `missing_column`, `incomplete_row`
(`NOT NULL` on INSERT), `not_null` (on UPDATE), `unique`, `primary_key`,
`check`, `after_held`, `policy`.

**Transitions**:

```text
arrives ──hold──▶ held ──retry, applies──▶ released (row deleted)
                   │ └─retry, rows deleted locally──▶ discarded (row deleted)
                   │ └─retry, still blocked──▶ held (reason updated)
                   ├─policy: Refetch──▶ held, refetch = 1 ──fresh copy──▶ held or released
                   │                                      └─origin passed, no copy──▶ discarded
                   └─consumer discard (scope, up to hlc)──▶ discarded
```

## `haex_crdt_held_rows_no_sync` (migration `0003_held_groups`)

One row per row a held group writes, for the lookups of R3 and R4.

| Column | Type | Rule |
|---|---|---|
| `group_id` | INTEGER NOT NULL | → `held_groups.id`, deleted with it |
| `table_name` | TEXT NOT NULL | target table; for a delete-log entry its target table |
| `row_pks` | TEXT NOT NULL | canonical PK JSON (`canonical_row_key`) |

- PRIMARY KEY `(group_id, table_name, row_pks)`.
- Index `(table_name, row_pks)`.
- The crate deletes these rows itself when it deletes a group; it does not
  rely on foreign-key enforcement, which is off during apply.

## `haex_crdt_origin_progress_no_sync` (migration `0004_origin_progress`)

| Column | Type | Rule |
|---|---|---|
| `origin` | TEXT PRIMARY KEY | hyphenated UUID |
| `hlc` | TEXT NULL | highest HLC received; NULL until something was |
| `floor` | TEXT NULL | HLC of the first refused group since the last `begin_pull`; `hlc` never reaches it |

- `hlc` only rises (compared with `hlc_order::compare`) and only in the
  transaction that applied or held what it covers (FR-019, FR-020).
- `floor` is set by a refusal, kept at the lowest refused HLC, and cleared
  by `begin_pull` (R5), which keeps it as the pending request of
  `0009_origin_progress_pending` until a pull completes (spec 013).

## Configuration

`DatabaseConfig::hold_limits: HoldLimits`

| Field | Default | Rule |
|---|---|---|
| `per_scope_bytes` | 256 MiB | sum of `bytes` per non-NULL scope |
| `unscoped_bytes` | 256 MiB | sum of `bytes` with NULL scope |

`DatabaseConfig::hold_policy: Arc<dyn HoldPolicy>`, default `NoHoldPolicy`.
