# Data Model: Write statements cost what they did before signing

Nothing stored changes. The entities below live in memory for one transaction.

## Reused statement table (per `CrdtTransaction`)

| Field            | Meaning                                                                                |
| ---------------- | -------------------------------------------------------------------------------------- |
| key              | the statement text exactly as the caller passed it                                     |
| `sql`            | the text to run: rewritten for a write, unchanged for a `SELECT`                       |
| `charges`        | whether the call's parameters count against the transaction's size limit (writes only) |
| `drops_table`    | always `false` for a stored entry (a `DROP` is never stored)                           |

Rules:

- Only a `SELECT`, `INSERT`, `UPDATE` or `DELETE` whose `prepare` succeeded is stored.
- Any other statement, and `copy_rows_verbatim`, clears the table before it runs, whether it then succeeds or fails.
- A failed run of a stored statement (a constraint, an interrupt) leaves the entry: the rewrite is still right.
- The table ends with the transaction; nothing is shared between transactions.

## Transaction HLC (per `CrdtTransaction`)

| State     | Meaning                                                                                   |
| --------- | ----------------------------------------------------------------------------------------- |
| not taken | no statement was rewritten yet; nothing read or persisted                                 |
| taken     | the timestamp read from `current_hlc()` at the first rewrite, persisted once; the slot of `ConnectionContext` is marked written, so the triggers stamp the same value |

Transitions: not taken → taken at the first rewritten write. The commit and rollback hooks clear the slot; the next
transaction starts not taken.

## Batch signing (default of `SignatureProvider::sign_columns`)

| Input                      | Path                                                                       |
| -------------------------- | -------------------------------------------------------------------------- |
| fewer than 256 preimages, or one core | each preimage signed on the calling thread, in order            |
| 256 or more, several cores | contiguous chunks, one scoped thread per chunk, results joined in order    |

Error: the error of the earliest failing chunk; no signature is stored (the commit fails as before).
