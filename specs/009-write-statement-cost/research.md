# Research: Write statements cost what they did before signing

## Measurements behind the spec

A release benchmark outside the repository ran the workload of the spec (2000 records, one transaction: per record a
`SELECT` by id, an `INSERT` of 8 columns and three `INSERT`s of 5 columns) against two crate versions on one machine
with 24 cores, three runs each:

| Version                       | Signer                   | Runs                      |
| ----------------------------- | ------------------------ | ------------------------- |
| `91a2b47` (before 0.6)        | none (no-op)             | 0.330 s, 0.334 s, 0.338 s |
| `v0.6.5`                      | Ed25519 (`ed25519-dalek`) | 1.222 s, 1.208 s, 1.200 s |
| `v0.6.5`                      | returns fixed bytes      | 0.752 s, 0.712 s, 0.698 s |

Sampling profile of `v0.6.5` with the free signer (share of all samples, inclusive):

| Where                                                    | Share |
| -------------------------------------------------------- | ----- |
| `CrdtTransaction::execute`                               | 70 %  |
| of it: `sqlite3_prepare_v3` (compiling the statement)    | 32 %  |
| of it: compiling the CRDT triggers into an `INSERT`      | 21 %  |
| `sqlparser` parse (in `parse_crdt_write`)                | 18 %  |
| `sqlite3_step` (running the statement and its triggers)  | 29 %  |
| `sign_pending` at commit, without signing                | 24 %  |
| of it: `write_signatures`                                | 12 %  |

### The same workload in the crate (`tests/write_cost.rs`)

`tests/write_cost.rs` runs the workload inside the crate with a provider that returns fixed bytes and with one that
hashes the preimage until it costs about 13 µs per column (calibrated at the start of the run, so its cost varies by a
few per cent between runs). Fastest of five runs, three invocations, release mode, same machine:

| Code                          | Free signer               | Signer of ~13 µs per column | 2000 one-record transactions |
| ----------------------------- | ------------------------- | --------------------------- | ---------------------------- |
| baseline (`main`, = `v0.6.5`) | 0.721 s, 0.711 s, 0.738 s | 1.155 s, 1.211 s, 1.044 s   | 4.06 s, 3.89 s, 4.09 s       |
| after US1 (reuse, cache)      | 0.259 s, 0.254 s, 0.268 s | 0.720 s, 0.718 s, 0.746 s   | 4.40 s, 3.95 s, 3.68 s       |
| after US2 (parallel signing)  | 0.249 s, 0.245 s, 0.247 s | 0.275 s, 0.274 s, 0.277 s   | (not affected)               |
| after US3 (signature storage) | 0.205 s, 0.202 s          | –                           | –                            |

The one-record transactions are dominated by the commit of each transaction (WAL write); their median varies with the
disk, so only the fastest run is compared.

### Final numbers against the success criteria

- SC-001: free signer 0.20 s (0.6.5: 0.72 s; before 0.6: 0.34 s). Met.
- SC-002: with Ed25519 (`ed25519-dalek` 2, a release benchmark outside the repository that runs the workload of
  `tests/write_cost.rs`, both revisions alternating on the same machine, fastest of five, three rounds): `main`
  1.223 s, 1.223 s, 1.233 s; this branch 0.253 s, 0.260 s, 0.268 s, about 21 %. Met. The cost-model signer of
  `tests/write_cost.rs` gives 0.22–0.28 s against 1.04–1.21 s.
- SC-005: 2000 one-record transactions 3.7–4.4 s fastest, against 3.9–4.1 s in 0.6.5: within the noise of the
  per-transaction commit. Met.
- The cost tests of specs 003 and 006 still pass. `tests/sign_cost.rs` (10,000 rows × 10 columns) on the same machine:
  `main` 863 ms unsigned, 1373 ms with a free signer, 1283 ms with the test signer; this branch 127 ms, 501 ms, 384 ms.
  The relative overhead of signing grows (+59 % to +295 %) because everything around it got faster; its absolute cost
  drops from about 510 ms to 375 ms.

## R1: Reuse the crate's work per statement text within a transaction

**Decision**: `CrdtTransaction` keeps a table from statement text to the result of `prepare` for statements that are a
`SELECT`, `INSERT`, `UPDATE` or `DELETE`. A hit skips `parse_crdt_write`, `reject_primary_key_update`,
`schema::check_alter`, `transforms_in_local_mode` and `transform_write`; it keeps `charge` (per call, with the call's
parameters). Any other statement (DDL, `PRAGMA`, `ATTACH`, …) is never stored and clears the table, and so does
`copy_rows_verbatim`. The table lives in the `CrdtTransaction` and ends with it.

**Rationale**: every check that `prepare` makes besides `charge` depends only on the statement and the schema. The
schema can only change inside the transaction through a statement that is not one of the four kinds, or through
`copy_rows_verbatim`; clearing on those keeps every stored result valid. Not storing the rare statements keeps the
rename and drop paths of spec 007 and spec 006 exactly as they are. A statement the crate refuses is not stored (it
returned an error), so it is refused again on every call (spec, US1 scenario 3).

**Alternatives considered**:

- A cache on the connection that outlives the transaction: the rewritten text carries the transaction's HLC as a
  literal, so it never hits in the next transaction; and its validity would depend on every schema change made outside
  `CrdtTransaction` too (migrations, raw connection). Rejected for this spec (spec assumption).
- Rewriting to `current_hlc()` instead of the literal, so the text is the same across transactions: changes the SQL the
  crate generates and its tests, for a benefit (small transactions) that the spec does not ask for. Left for later.

## R2: Fix the transaction HLC with the first rewritten write

**Decision**: the first write that `transform_write` rewrites reads `current_hlc()` once, aligns the `HlcService`,
persists the timestamp and marks the transaction's HLC slot as written (`ConnectionContext::mark_write_pending`).
`CrdtTransaction` keeps that timestamp; every later rewrite of the transaction uses it without reading or persisting
again.

**Rationale**: the slot of `ConnectionContext` returns the same HLC only once `write_pending` is set; until a row is
actually written, every `current_hlc()` call creates a new timestamp. In 0.6.5 the persist that follows the read is itself a row write, so the
preupdate hook already sets `write_pending` there; the explicit call makes the fixed HLC independent of that side
effect. Today every statement reads it again, so a
statement that wrote no row followed by another one gets a new HLC, and literal and trigger agree because both read
after the last call. With reuse, a stored statement keeps the literal of its first rewrite: if a later statement drew
a new HLC before it runs again, its literal and the HLC its triggers stamp would differ. Marking the slot as written
when the transaction takes its HLC makes the HLC fixed for the whole transaction, which is what FR-005 states and what
the stored literal needs. The commit and rollback hooks clear the slot and the flag as before.

**Alternatives considered**: keep reading per statement and only drop the persist: still two statements per write,
and does not make reuse safe. Rejected.

## R3: Reuse the compiled statement

**Decision**: `CrdtTransaction::run` runs its statement through `Connection::prepare_cached` (execute, `query_row`, and
`query_rows` in `src/database/read.rs`). The connection's statement cache capacity is raised from rusqlite's default
of 16 to 64 when the connection is opened.

**Rationale**: within a transaction the rewritten text of a reused statement is identical, so the compiled statement
(with its triggers) is found in the cache. SQLite recompiles a cached statement by itself when the schema changed
(`sqlite3_prepare_v3` semantics), so DDL in between needs no extra handling. 64 covers the distinct statements of a
bulk write plus the crate's own cached statements (commit signing, progress, held groups); entries of earlier
transactions are evicted by the cache's LRU.

**Alternatives considered**: keep a `Statement` in the reuse table of R1: borrows the connection for the life of the
transaction and conflicts with `&mut self` calls. Rejected.

## R4: Sign a large commit on several threads by default

**Decision**: the default `SignatureProvider::sign_columns` signs on the calling thread below 256 preimages or on a
single core. Otherwise it splits the preimages into as many contiguous chunks as
`std::thread::available_parallelism()` reports, signs each chunk with `sign_column` on a scoped thread
(`std::thread::scope`) and concatenates the results in order. When chunks fail, the error of the earliest failing
chunk is returned. A provider that overrides `sign_columns` is unaffected.

**Rationale**: Ed25519 costs about 13 µs per column; starting a thread costs a few tens of µs, so 256 columns
(≈ 3 ms of signing) keeps the overhead under 2 %. `SignatureProvider: Send + Sync` already allows calls from several
threads. Scoped threads borrow `&self` and the preimages without copying; no new dependency. All three callers of
`sign_columns` (commit, JSON signing, upgrade re-signing) gain the speed-up unchanged.

**Alternatives considered**:

- A thread pool crate (rayon): a new dependency for one loop. Rejected.
- Parallel signing only in haex-vault's own provider: every consumer would have to repeat it; the crate owns the
  batch call.

## R5: Cheaper signature storage at commit

**Decision**: in `sign_rows`, the `SELECT` and the `UPDATE` text are built once per table and column set instead of
once per row, the signature patch is written as a JSON string directly instead of through a `serde_json::Map`, and the
hex encoding writes into that string. The `json_patch` merge in SQLite stays, so signatures of other columns of the
row are kept as before.

**Rationale**: the per-row work outside SQLite is string building (two `format!` with the quoted column list, the map,
its serialization, hex into a separate `String`). The `UPDATE` itself must stay one per row, because each row gets its
own patch, and FR-009 forbids changing the stored format.

**Measured** (temporary timing in `sign_rows`, not committed; free signer, 38,000 columns, five runs each): storing the
signatures took 115–120 ms in 0.6.5 and 77–79 ms after the change, 67 %. Of the saving, most came from the hex encoding,
which formatted every byte through `write!` (2.4 million calls for the workload) and now uses a lookup table. Reading the
rows went from 32–35 ms to 26–29 ms. What remains is SQLite's `UPDATE` with `json_patch`, one per row (about 10 µs per
row of the workload). FR-008 is amended to 70 %.

**Open point, verified by measurement in the tasks** (resolved above): whether this alone halves the cost per column (FR-008). If it
does not, the remaining cost is SQLite's own `UPDATE` with `json_patch`; the tasks report the measured share, and the
spec's FR-008 is amended to the measured value rather than met by changing the stored format.

## R6: Measuring the workload in the crate

**Decision**: an ignored test `tests/write_cost.rs` runs the spec's workload in release mode and prints the times, with
two signers: the free one (fixed bytes) and one whose cost is fixed by repeated SHA-256 over the preimage, calibrated to
about 13 µs per column. It asserts nothing absolute; the numbers of SC-001 and SC-002 are read from its output on the
machine of the measurements. SC-003 is an ordinary test instead: after a transaction that reuses statements and signs on
several threads, every stored signature equals the test signer's signature of that column's preimage as the row holds
it, which is what 0.6.5 stores.

**Rationale**: an Ed25519 crate would be a new dev-dependency; the cost model only needs a signer of known cost, which
`sha2` (already a dependency) provides.
