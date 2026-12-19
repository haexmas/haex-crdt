# Contract: public API changes

All changes are breaking for 0.x (minor bump); the commit carries `!` and a `BREAKING CHANGE:` footer.

## Setup

```rust
pub enum CrdtSetupError {
    // removed: PrimaryKeyComposite { .. }
    // removed: PrimaryKeyForeignKey { .. }
    PrimaryKeyMissing { .. },          // unchanged
    PrimaryKeyNullable { .. },         // unchanged
    /// A `UNIQUE` index whose collisions the crate cannot resolve.
    UniqueIndexUnresolvable {
        table_name: String,
        index_name: String,
        reason: UniqueIndexReason,
    },
    // ...
}

pub enum UniqueIndexReason {
    /// All columns `NOT NULL` and the name does not end in `_merge`.
    NotNullWithoutMerge,
    /// The index has a `WHERE` clause.
    Partial,
    /// The index covers an expression.
    Expression,
}
```

Raised at trigger setup and, for every synced table, on every open, as the key errors are.

## Apply

```rust
pub struct ApplyReport {
    // ...
    pub unique_cleared: usize,         // unchanged
    /// Rows merged away into a survivor by a merge index.
    pub merged: usize,
}

pub struct ApplyOutcome {
    // ...
    /// Conflicts that became open on this store during this call, detected here or received.
    pub conflicts: Vec<OpenedConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedConflict {
    pub key: ConflictKey,
}
```

A held group released by a later retry reports its conflicts in the retry's outcome the same way.

## Conflicts

```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConflictKey {
    pub table_name: String,
    pub index_name: String,
    pub loser_pks: String,   // canonical row key (JSON object)
    pub claim_hlc: String,
    pub claim_digest: String, // SHA-256 of canonical displaced-cell JSON
}

pub struct Conflict {
    pub key: ConflictKey,
    pub winner_pks: String,
    /// column name → displaced value, as SQLite values with their HLC and signature.
    pub displaced: Vec<DisplacedValue>,
}

pub struct DisplacedValue {
    pub column: String,
    pub value: serde_json::Value,   // spelled as the crate spells values (BLOB as {"$blob_hex": ...})
    pub hlc: String,
    pub signature: Option<serde_json::Value>, // provider-owned JSON signature
}

impl Database {
    /// The open conflicts of `tables`. Empty `tables` returns an empty list.
    pub fn conflicts(&self, tables: &[&str]) -> Result<Vec<Conflict>>;

    /// Marks `key` resolved. Fails with `DatabaseError::ConflictOutOfScope` when `key.table_name`
    /// is not in `tables`, and changes nothing; an unknown or already resolved key is no error.
    pub fn resolve_conflict(&self, tables: &[&str], key: &ConflictKey) -> Result<()>;
}
```

The consumer writes the data that resolves a conflict (a new value for the losing row, say) with its ordinary writes;
`resolve_conflict` only closes the record. Both tables are crate tables: a guarded write cannot touch them.

## Unchanged

`derived_id` and `crdt_derived_id` stay. `ApplyPolicy::local_signer` keeps its meaning: without it a store clears
nothing, merges nothing and records no conflict.
