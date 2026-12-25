# Data model

`haex_crdt_origin_progress_no_sync` gains two nullable columns:

- `pending`: the lowest HLC of an open request for refused groups. `begin_pull` sets it from the
  floor, if there is one. Served progress and the next `begin_pull` stay below it. It never limits
  how far progress advances.
- `refused_to`: the newest HLC refused while a request is open. The floor keeps only the oldest.

`finish_pull` clears both once the peer served up to `refused_to` and no group at or below
`pending` was refused again. What arrived meanwhile does not count, since a push or another peer
may have brought it.

A merge keeps a map from every key it moved to the key the row ends at. Dropping a synced column
removes its clock, its signature and its queued resends. The wire format does not change. The
trigger version rises, so triggers are recreated on open.
