# Data Model: Served progress stays below held groups

The feature reads two existing tables and derives one value. It stores nothing itself.

## Progress (`haex_crdt_origin_progress_no_sync`)

Per origin: `hlc`, the newest HLC received (applied, held or skipped), and `floor`, set by a group refused at its scope's
limit. Spec 013 adds `pending`: the floor `begin_pull` took over, kept until `finish_pull` satisfies it. It caps the
served progress like a floor but not the progress.

## Held group (`haex_crdt_held_groups_no_sync`)

Per group: `origin`, `hlc` (its delivery HLC), scope, reason, changes. The feature reads `origin` and `hlc` only.

## Served progress (derived, not stored)

`ProgressVector`, origin → HLC:

- for every origin of the progress without a held group or floor: the progress;
- for an origin with held groups or a floor whose progress is at or beyond the lowest of them: just below it;
- for such an origin whose lowest bound has time 0: absent;
- never an origin the progress lacks, never above the progress.

It changes whenever a group is held, applied, discarded or dropped, and whenever the progress rises.
