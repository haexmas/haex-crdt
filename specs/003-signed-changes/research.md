# Research: Signed changes

Decisions behind [plan.md](plan.md). Each names what was chosen, why, and
what else was considered.

## R1. Where a local write gets its signature

**Decision**: The insert, update and delete-log triggers hand every column
they stamp to a crate SQL function, `haex_sign_column`, with the table,
column, HLC, value and the row's primary-key values. The function works in
one of two modes, chosen per transaction by the connection context:

- **Deferred** (every transaction the crate opens: `Database::write`,
  `write_guarded*`, migrations, the stamp pass, install): the function
  records `(table, primary key, column)` as pending and returns NULL. Before
  `COMMIT`, the crate reads the pending columns' current values, builds the
  signed data for all of them, has the provider sign them together and
  writes the signatures in one statement per row.
- **Immediate** (anything else, in practice SQL on a raw connection,
  including autocommit statements): the function signs at once and returns
  the signature, which the trigger stores.

The trigger removes the column's old signature in both modes. The commit
hook vetoes a commit while pending columns remain, so a path that forgets
to sign fails instead of committing unsigned values (FR-001 safety net).

**Rationale**: Q3 answer B (sign at commit, in the transaction) is possible
only where the crate controls the commit. An autocommit statement on a raw
connection commits right after its triggers ran, so there the trigger has
to sign. The two modes share the function, the signed data and the storage;
only the moment differs. One transaction has one HLC (the connection
context hands out one per transaction), so a column written twice in a
transaction is pending once.

**Alternatives considered**:
- Sign only in the trigger (Q3 option A): rejected by the operator; also
  calls the provider inside SQLite callbacks for every row of a bulk write.
- Sign only before `COMMIT` and veto every other commit: would make every
  raw-connection autocommit write fail.
- Sign at scan: the store would sign whatever is in the file at scan time,
  including values changed outside the crate, and a value could exist
  unsigned between write and scan.

## R2. What is signed and how it is stored

**Decision**: Unchanged signed data: `column_sig_preimage_from_parts`
(table, row key, column, HLC, canonical value JSON). The row key is built
by the scanner's own canonical encoding, drawn out of `scanner/emit.rs`
into a shared function, from the primary-key values the trigger passes, not
from SQLite's `json_object`. A local signature is the provider's
`sign_column` bytes as lowercase hex, the shape the install backfill
already stores. Remote signatures stay opaque JSON, stored and forwarded as
received.

**Rationale**: The receiving store rebuilds the signed data from the change
as the scanner emitted it. Signing over a differently spelled row key (a
REAL key, for instance) would give signatures no peer can verify. The hex
shape is already the crate's own for the signatures it makes.

**Alternatives considered**: a provider-defined JSON shape for local
signatures; deferred until a consumer needs it, since the bytes can carry
any structure the provider wants.

## R3. Batch signing in the provider

**Decision**: `SignatureProvider` gains
`sign_columns(&self, preimages: &[Vec<u8>]) -> Result<Vec<Vec<u8>>>`,
defaulting to `sign_column` per preimage. Deferred signing (R1) calls it
once per transaction. An empty signature is an error (FR-003).

**Rationale**: Lets a provider unlock a key once or use a batch interface
for a bulk write; costs nothing for a provider that does not care.

## R4. Verdicts and refusal per group

**Decision**: `verify_column` returns a `Verdict`: `Valid`,
`UnknownSigner`, `Invalid`. The preflight computes a verdict for every
change, a missing signature being `Invalid` without asking the provider.
`ApplyPolicy` gains `verdicts(&mut self, changes) -> Result<Vec<Verdict>>`;
its default answers `Invalid` for every change, so a custom policy that
does not verify refuses everything instead of accepting everything.
`SignatureApplyPolicy` implements it through the provider. The
classification pass of 0.6 then:

1. refuses a group with an `Invalid` change, reason
   `RefusalReason::Signature`;
2. holds a group with an `UnknownSigner` change and no invalid one, reason
   `HeldReason::UnknownSigner`;
3. classifies the rest as before.

A batch-level error remains only for what concerns the whole batch
(`on_before_apply`, structural preflight).

**Rationale**: FR-005 to FR-009. Refusing in the classification pass reuses
the 0.6 machinery: refused groups are reported, held groups are stored and
retried, the write never sees either. Defaulting a custom policy to
`Invalid` makes forgetting verification fail loudly.

**Alternatives considered**: refuse single changes instead of groups,
rejected in the spec (a partial transaction); keep the batch error and add
a lenient mode, rejected (one forged change stops sync).

## R5. Refusal report

**Decision**: `Refused` gains `reason: RefusalReason` with `Limit` (0.6's
full scope) and `Signature { change: usize }`, the index of the first
invalid change. `ApplyReport` counts signature refusals separately
(`refused_signature`).

**Rationale**: FR-008: a consumer must tell a security event apart from a
full hold scope without parsing anything.

## R6. Delivery stamp

**Decision**: `ColumnChange` gains `delivered_at: Option<String>`, an HLC
of the store that ships the change, serialized only when set. A change the
store wrote itself or applied ships without it, as in 0.6. A resent change
(R9) and every change the upgrade queues (R8) carry the resending store's
HLC. Everything that decides delivery uses the **delivery HLC**,
`delivered_at` if set, otherwise `hlc_timestamp`:

- the scanner's cursor and origin filter;
- `paginate_changes`, which keeps one delivery together;
- the origin and HLC a group is held, refused and progressed under;
- per-origin progress.

Everything that decides the value uses `hlc_timestamp` only: LWW, the
signed data, the delete shadow.

**Rationale**: Q2 answer A. The receiving store's progress for the
original origin may be past the original HLC; the resending store's
progress is not past its new delivery HLC. The pushing store is always the
origin of the delivery HLC, so a relay that checks origins needs no
exception.

**Accepted risk**: the delivery stamp is not signed. Altering it can only
make a peer skip or re-request a delivery, which whoever can alter
traffic can do anyway by dropping it; it cannot change a value.

## R7. Progress after a signature refusal (corrects FR-010)

**Decision**: A group refused for its signature does **not** hold its
origin's progress back. The store records the refusal in the outcome and
progress passes it. Groups refused for a full hold scope keep 0.6's floor.

**Rationale**: A floor makes the peer send the group again on every pull,
and a group with an invalid signature is invalid on every pull: progress
for that origin would stay below it forever. With the hard cut (Q1), every
unsigned group a store sent before its upgrade would freeze its progress
on every upgraded peer for good, since the relay keeps serving those old
unsigned copies. The honest copy of such values arrives by resend under a
new delivery HLC (R8, R9), which progress does not block.

**Alternatives considered**: keep the floor (FR-010 as first written):
permanent refetch loop as above; let the consumer acknowledge refusals to
lift the floor: puts a security decision on every consumer for no gain.

## R8. Upgrade (refines FR-015)

**Decision**: One pass on the first open with the new version, after the
HLC is initialized and unstamped rows are stamped:

1. For each synced table, in its own `IMMEDIATE` transaction: sign every
   column with an HLC, under that HLC, in bulk (R3); queue every such
   column for resend under one delivery HLC of this store (R9); record the
   table as done in a crate setting.
2. Sign the changes of every held group the same way.
3. Record the upgrade as complete.

`open` returns only after the pass completes. An interrupted pass resumes
with the tables not yet recorded.

*Amended during implementation*: each row gets a delivery HLC of its own
rather than one per table, since one delivery of a whole table is one group
too large to page or hold. The pass runs just before the stamp of
unstamped rows, whose rows are new writes and need no resend. Signing and queueing **all** values, not
only the store's own, is a refinement of FR-015.

**Rationale**: FR-012 to FR-014. Per-table transactions bound the size of
one transaction; the record makes the pass resumable and once-only. All
values, because a store that never upgrades again (a lost device) would
otherwise leave its values unsigned at the relay forever, and a store that
joins later could never receive them. Each upgraded store resends
everything once; a duplicate changes nothing (same HLC and value), so the
cost is one-time traffic of each store's size per store.

## R9. Resend instead of restamp

**Decision**: A crate table `haex_crdt_resend_no_sync` holds one entry per
column to resend: table, row key, column, delivery HLC. When the fan-out of
a delete keeps a row because a shipped column is newer than the delete, it
queues every shipped column that is not newer than the delete, under the
apply transaction's HLC of this store as delivery HLC, unless an entry for
that column already exists (FR-021). The scanner emits a queued column as
it is stored now: value, own HLC and signature, plus `delivered_at`. That is
the original write unless a newer one replaced it, which is then forwarded
the same way and loses nothing. An entry needs no removal for correctness:
once a peer's cursor for this store is past its delivery HLC, the entry is
never selected for that peer again. Entries are pruned with the existing
retention cleanup, by the same cutoff as delete-log entries, and when their
row is deleted. `restamp_row`, `columns_to_restamp` and the restamp parts
of `resurrect.rs` go.

**Rationale**: FR-017 to FR-022. A table, because the entries must survive
a restart and be found by the scanner per table; the dirty table holds only
table names, the held-groups table only inbound groups.

## R10. Accepting columns older than a delete

**Decision** (amended during implementation): The delete-shadow check
exempts a row that is being brought back: the row exists in the table, or
the same apply writes a column of it that is newer than the delete. Such a
row's older columns go through LWW against the stored column HLCs. The
engine already decided this way per row group (`insert_shadowed` compares
the newest staged HLC and is skipped for an existing row), so no code
changes here.

The fan-out queues **every** column the kept row ships, the ones newer than
the delete included, once one of them is not newer (R9). The resend
therefore always carries the column that keeps the row, and brings the row
back by itself wherever it lands, before or after the newer write. A column
for a row that neither exists nor comes back in the same apply is shadowed
as in 0.6, resent or not. No `HeldReason::AwaitingNewerWrite`.

**Rationale**: FR-019 and User Story 4 scenario 3. The first design held a
resent change for an absent row until a newer write brought the row back.
That hold never ends when the delete wins for good: the upgrade (R8)
resends every value, including rows other stores deleted after the last
write, and a group is a whole delivery, so one such row would hold the
whole table's delivery forever. Shipping the newer column with the resend
gives the receiver everything it needs to decide in one apply, the same way
whatever the order. The cost is that the newer columns ship once more,
which changes nothing on a store that has them (same HLC and value).
A delivery that still lacks a required cell is held as an incomplete row,
as in 0.6 (US4-5).

## R11. The no-op provider

**Decision**: `NoopSignatureProvider` moves behind
`#[cfg(any(test, feature = "test-support"))]`. A new feature `test-support`
is for consumers' dev-dependencies. The crate's own tests get a
deterministic `TestSigner` (keyed SHA-256 over the signed data, `sha2` is
already a dependency) that can also answer `UnknownSigner` and `Invalid`
for chosen keys.

**Rationale**: FR-023. A feature a consumer enables only in
dev-dependencies keeps application builds free of an unsigned mode.

## R12. Release and breaking changes

**Decision**: 0.7.0, as `feat(...)!:` commits with `BREAKING CHANGE:`
footers:

- `SignatureProvider::verify_column` returns `Verdict`; `sign_columns`
  added;
- `ApplyPolicy::verdicts` added, defaulting to refusal;
- `ColumnChange.delivered_at` added (struct literals break);
- `Refused.reason`, `ApplyReport.refused_signature`, `HeldReason`
  variants;
- `NoopSignatureProvider` only with `test-support`;
- unsigned changes are refused;
- trigger version 7, crate migration `0005`, the upgrade pass on open.

## R13. Cost (SC-005)

**Decision**: A `#[ignore]` measurement test like `tests/apply_cost.rs`
writes 10,000 rows of 10 columns in one transaction, once with signing
through a provider that returns constant bytes (provider time about zero)
and once with signing switched off by a test-only switch, alternating
pairs as in spec 002. The crate's overhead must stay within 5%. The
provider's own time is the consumer's.

**Amended after measurement (2026-12-08)**: the overhead was +77%, about
half of it the stored signatures themselves (128 hex digits per column in
the signature map); signing inside the trigger still cost +50%. After
optimizing the bookkeeping (pending columns per row, primary key and HLC
from the trigger, one provider call per transaction) it is +55% to +61%.
SC-005 now allows 70%; the figures are in `cost.md`.

**Rationale**: Separates what the crate adds (bookkeeping, signed data,
the write of the signatures) from the cryptography, which the crate does
not choose.
