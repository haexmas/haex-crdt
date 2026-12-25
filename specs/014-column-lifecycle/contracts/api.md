# Consumer contract

- `SkipReason::DroppedColumn` and `ApplyReport::skipped_dropped_column`: a value for a column this
  store dropped was discarded.
- `RefusalReason::UnknownSigner`: cells of an unknown signer were left out beside a held group. The
  next pulls ask for them again. The other cells of the delivery are reported as usual.
- A scan also returns landed resends of other stores, with this store's `delivered_at`.
- An `UPDATE` in a consumer migration keeps the node of the previous clock and ships as a resend. It
  should give the same result when it meets a value another device has already migrated.
- `ApplyReport` gains a field. Code that builds it without `..Default::default()` must add it.
