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
release. `ApplyPolicy::on_constraint` keeps its signature; it is called
for fewer `UNIQUE` refusals.

After spec 003, one provided trait method:

```rust
pub trait ApplyPolicy {
    // … existing methods unchanged …

    /// The provider that signs the one write the core makes as this store
    /// during the call: the clear of a `UNIQUE` collision. Default: `None`,
    /// no clear; the collision goes to `on_constraint`.
    fn local_signer(&self) -> Option<&dyn SignatureProvider> {
        None
    }
}
```

`SignatureApplyPolicy` returns its provider. Not breaking: a custom policy
keeps compiling and keeps its behaviour before this feature.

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
   are stamped with an HLC of this store just after the newest claim,
   signed with the policy's `local_signer`, and their table is marked
   dirty. A policy without a local signer gets no clear: step 3.
3. Otherwise the refusal reaches `on_constraint` with
   `ConstraintKind::Unique` as before; `SignatureApplyPolicy` holds the
   group.
4. A `NOT NULL`, partial or expression `UNIQUE` index, and every
   `PRIMARY KEY`, `NOT NULL` and `CHECK` refusal, behave exactly as before.

## Consumer obligations

- After an apply with `unique_cleared > 0` the store has local changes; a
  consumer that pushes only after local writes should push after applies
  too (it already must for the resends of spec 003).
- A consumer that wants to keep both values renames on its own before
  syncing; the crate never invents a value.
