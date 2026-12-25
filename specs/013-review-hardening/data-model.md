# Data model

`haex_crdt_origin_progress_no_sync` gains one nullable column: the start of a pull that has not
completed. `begin_pull` sets it, served progress and the next `begin_pull` honour it, and
`finish_pull` clears it once the peer served up to it and the group was not refused again. What
arrived meanwhile does not count, since a push or another peer may have brought it. It never limits how far progress advances.

A merge keeps a map from every key it moved to the key the row ends at. Dropping a synced column
removes its clock, its signature and its queued resends. The wire format does not change. The
trigger version rises, so triggers are recreated on open.
