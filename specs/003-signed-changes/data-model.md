# Data model: Signed changes

Storage and in-memory state this feature adds or changes. Decisions in
[research.md](research.md).

## Column signatures (existing column, new rule)

`haex_column_sigs_no_sync` on every synced table: a JSON object, column
name → signature.

- **Local write**: the signature is the provider's `sign_columns` bytes as
  lowercase hex, over `column_sig_preimage_from_parts(table, row key,
  column, HLC, value)` (R2).
- **Remote apply**: the signature as received, opaque JSON.
- **Invariant**: every tracked column with an entry in the column-HLC map
  has a signature entry made over that HLC and the column's current value.
  It holds after every commit (R1); the scanner checks presence (FR-004).

## Pending signatures (in memory, per connection and transaction)

Kept in the connection context beside the transaction's HLC slot.

| Field | Meaning |
|---|---|
| `table` | table name |
| `row_key` | canonical row key (R2) |
| `column` | column name |

- Unique per `(table, row_key, column)`; one transaction has one HLC.
- Filled by `haex_sign_column` in deferred mode; drained by the crate's
  pre-commit signing step; cleared by the rollback hook.
- The commit hook vetoes a commit while it is not empty.

## Resend queue (new table, migration `0005_resend.sql`)

`haex_crdt_resend_no_sync`:

| Column | Type | Meaning |
|---|---|---|
| `table_name` | TEXT NOT NULL | synced table |
| `row_pks` | TEXT NOT NULL | canonical row key |
| `column_name` | TEXT NOT NULL | column to resend |
| `delivered_at` | TEXT NOT NULL | delivery HLC of this store |
| | PRIMARY KEY (`table_name`, `row_pks`, `column_name`) | one entry per column (FR-021) |

Index on `(table_name, delivered_at)` for the scanner's cursor.

- **Written by**: the fan-out of a delete that keeps a row (R9); the
  upgrade pass (R8).
- **Read by**: the scanner, which emits the column's current value, HLC
  and signature with `delivered_at`.
- **Removed by**: the retention cleanup (delete-log cutoff); deleting the
  row.

## Upgrade record (crate settings)

Keys in the existing crate config table:

| Key | Value |
|---|---|
| `signatures_upgrade` | `complete` once the pass finished |
| `signatures_upgrade_table:<name>` | `done` per table signed and queued |

Removed per table when the pass completes.

## Held groups (existing tables, new reasons)

`haex_crdt_held_groups_no_sync.reason` gains:

| Reason | Detail | Meaning |
|---|---|---|
| `unknown_signer` | signer as the provider names it, if any | held until the provider knows the signer (FR-009) |
| `awaiting_newer_write` | table | a resent column whose row is not back yet (R10) |

`origin` and `hlc` of a held group are its delivery origin and delivery
HLC (R6). The stored `changes` keep `delivered_at`.

## Change on the wire

`ColumnChange` gains `delivered_at: Option<String>`. Absent: delivery HLC
= `hlc_timestamp`, as in 0.6. Present: an HLC of the store that ships the
change; decides delivery and progress only (R6).

## Outcome

- `Refused.reason: RefusalReason` = `Limit` | `Signature { change }`.
- `ApplyReport.refused_signature: usize`, the changes of groups refused for
  their signature.
- `Verdict` = `Valid` | `UnknownSigner` | `Invalid`.

## State transitions of a remote group

```text
received ──verdicts──┬─ any Invalid ─────────────► refused (Signature), progress passes
                     ├─ any UnknownSigner ───────► held (unknown_signer) ──retry──┐
                     └─ all Valid ──► 0.6 classification                          │
                                      ├─ resend, row absent ─► held (awaiting_newer_write) ──retry──┐
                                      └─ … as in 0.6 (applied / held / refused Limit)               │
                                         ◄──────────────────────────────────────────────────────────┘
```
