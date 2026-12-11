# Data Model: Served progress stays below held groups

No stored data changes. The feature reads two existing tables and derives one value.

## Progress (`haex_crdt_origin_progress_no_sync`)

Per origin: `hlc`, the newest HLC received (applied, held or skipped), and `floor`, set by a group refused at its scope's
limit. Unchanged.

## Held group (`haex_crdt_held_groups_no_sync`)

Per group: `origin`, `hlc` (its delivery HLC), scope, reason, changes. The feature reads `origin` and `hlc` only.

## Served progress (derived, not stored)

`ProgressVector`, origin → HLC:

- for every origin of the progress without a held group: the progress;
- for an origin with held groups whose progress is at or beyond the oldest of them: just below that oldest HLC;
- for such an origin whose oldest held HLC has time 0: absent;
- never an origin the progress lacks, never above the progress.

It changes whenever a group is held, applied, discarded or dropped, and whenever the progress rises.
