# Data Model: Linear statement cost in large write transactions

All entities live in memory for the length of one write transaction. Nothing is stored.

## Pending columns (`SigningState`, existing)

| Field      | Meaning                                                                               |
| ---------- | ------------------------------------------------------------------------------------- |
| `deferred` | whether the transaction signs at commit                                               |
| `rows`     | the pending rows, in the order first stamped                                          |
| `index`    | `(table, row key)` to the row's position in `rows`                                    |
| `journal`  | **new**: the journal of the statement that is running, if one is (`StatementJournal`) |

A pending row (`PendingRow`, unchanged) has a table, a row key, primary key values (optional), an HLC (optional;
`None` once its columns disagree) and its columns, each once, in the order first stamped.

## Statement journal (`StatementJournal`, new, private)

| Field       | Meaning                                                                    |
| ----------- | -------------------------------------------------------------------------- |
| `rows_len`  | the number of pending rows when the statement began                        |
| `undo`      | the changes the statement made to rows before `rows_len`, in their order   |

An undo entry is one of:

- `ColumnAdded { row }`: the statement appended a column to `rows[row]`; undo pops it;
- `HlcCleared { row, previous }`: the statement set `rows[row].hlc` from `previous` to `None`; undo restores
  `previous`.

## Life cycle

```text
begin_statement   journal = Some { rows_len: rows.len(), undo: [] }
record_stamp      row < rows_len: change journaled; row >= rows_len: not journaled
end_statement     journal = None                                   (success)
undo_statement    replay undo in reverse; drop index entries of rows[rows_len..];
                  rows.truncate(rows_len); journal = None          (failure)
take / clear /
rename_table /
retain_tables     journal = None   (rows renumbered or gone)
```

**Invariant**: after `undo_statement`, `rows` and `index` equal their values at `begin_statement`, with `deferred`
unchanged.
