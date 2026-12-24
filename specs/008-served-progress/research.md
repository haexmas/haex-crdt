# Research: Served progress stays below held groups

## R1. A separate method, not a changed `progress()`

**Decision.** Add `Database::served_progress()`; leave `progress()` as it is.

**Rationale.** `progress()` answers "what did this store receive", which a consumer needs to decide whether it is
behind a peer and what to request. Lowering it would make a store ask again for groups it already holds. The served
value answers a different question, "what can this store deliver", and only the serving side needs it.

**Alternatives considered.** Lowering the stored progress while a group is held: a pull from the origin would then
send the held group again and again. Serving held groups from the hold table: their changes may wait for a table the
puller lacks too, and the consumer builds its pages from its tables; the cap is enough to keep the puller asking.

## R2. Computed on read, nothing stored

**Decision.** The cap is computed from the held groups each time; no column or table records it.

**Rationale.** The one exception came with spec 013: the request for a refused group, which
no table holds, is stored with the progress until a pull completes. A group leaves the hold table when it applies, is discarded or is dropped after a fresh copy passed it.
Every one of those paths would otherwise have to lift a stored cap. Reading the held groups' origin and HLC is cheap.

## R3. The same lowering as `begin_pull`

**Decision.** Use the lowering `begin_pull` already applies for groups marked for a fresh copy: an origin at or beyond
the oldest bound goes to just below it; when nothing lies below (time 0), the origin is dropped.

**Rationale.** Dropping the origin means "nothing of it is claimed", which is what a cap below every real HLC means for
a peer that takes the vector over. One helper keeps both uses equal. An origin the progress does not name stays out
(FR-003), since the lowering only touches origins present in the vector.

## R4. Rows that mix capped and served cells stay the consumer's concern

**Decision.** The crate supplies the cap only. Which cells of a row the consumer sends when some lie beyond the cap
stays in its serving code.

**Rationale.** The consumer builds pages by scanning its tables (haex-vault's `outbound.rs`, with the row filter of its
#1360). The crate does not serve pulls itself; moving the paging into the crate is a larger change than this fix.
