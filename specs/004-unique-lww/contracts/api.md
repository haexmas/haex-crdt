# Contract: public API and behaviour of UNIQUE resolution

## API change

One public field, on a type exported from the crate root:

```rust
pub struct ApplyReport {
    // … existing counters unchanged …

    /// Cells this call set to `NULL` to end a collision on a `UNIQUE`
    /// index, because the store already held the newer claim on the value.
    /// Each clear is stamped as a local write: the next scan ships it.
    pub unique_cleared: usize,
}
```

Breaking for code that builds `ApplyReport` with a struct literal and no
`..Default::default()`; ships as `feat(apply)!:` in the next 0.x minor
release. No function signature, trait or config field changes.
`ApplyPolicy::on_constraint` keeps its signature; it is called for fewer
`UNIQUE` refusals.

## Behaviour

Binding for every apply entry point (`Database::apply_remote_changes`, the
raw `apply_remote_changes` and `apply_remote_changes_with`, `retry_held`, the automatic retry after a
migration):

1. A remote write refused by a `UNIQUE` index is retried after the other
   writes of its phase, as before.
2. If it is still refused, the store looks for a collision on each eligible
   index (see [data-model.md](../data-model.md)). If its own row holds the
   newer claim and the index has a nullable column, the write is made with
   those columns `NULL` and the rest of the group lands. The cleared cells
   are stamped with a fresh local HLC, their signatures are removed (they
   ship unsigned until spec 003), and their table is marked dirty.
3. Otherwise the refusal reaches `on_constraint` with
   `ConstraintKind::Unique` as before; `SignatureApplyPolicy` holds the
   group.
4. A `NOT NULL`, partial or expression `UNIQUE` index, and every
   `PRIMARY KEY`, `NOT NULL` and `CHECK` refusal, behave exactly as before.

## Consumer obligations

- After an apply with `unique_cleared > 0` the store has local changes; a
  consumer that pushes only after local writes should push after applies
  too (it already must for resurrection restamps).
- A consumer that wants to keep both values renames on its own before
  syncing; the crate never invents a value.
