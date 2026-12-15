# Contract: public API touched by spec 009

No type, function or signature of the public API changes. One documented behaviour does.

## `SignatureProvider::sign_columns` (default method)

Before (0.6.5):

> Sign several preimages at once, in order. […] The default signs each preimage with `sign_column`.

After:

> Sign several preimages at once, in order. […] The default signs each preimage with `sign_column`. For 256
> preimages or more on a device with several cores, it does so on several threads at once, each signing a contiguous
> part; the result is in the order of the preimages, and when signing fails the error of the earliest failing part is
> returned. A provider that must not be called from several threads at once overrides this method.

Guarantees kept:

- `sign_columns` is called once per commit with all preimages of the commit, in commit order, also when overridden.
- The number and order of the returned signatures, and the failure of the commit on an error, are unchanged.

## `CrdtTransaction` (behaviour only)

- `execute`, `query_row`, `query_map` and `query_with_columns` return the same results and errors as in 0.6.5.
- A statement text run again in the same transaction is not parsed or rewritten again (spec FR-001) until a statement
  other than `SELECT`, `INSERT`, `UPDATE` or `DELETE`, or `copy_rows_verbatim`, ran in between.
- Every stamp of one write transaction carries the same HLC (spec FR-005).
