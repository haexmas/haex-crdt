# Contract: public API of signed changes

The surface a consumer programs against. Names are binding for the plan;
exact generics and lifetimes are settled in the implementation. Every type
below is exported from the crate root. Decisions in
[../research.md](../research.md).

## Provider

```rust
pub enum Verdict {
    /// The signature matches and its signer belongs to the vault.
    Valid,
    /// The signature names a signer this provider does not know (yet).
    UnknownSigner,
    /// The signature does not match, cannot be read, or its signer was
    /// revoked.
    Invalid,
}

pub trait SignatureProvider: Send + Sync {
    /// Signs the signed data of one column. Must not return empty bytes.
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>>;

    /// Signs several at once; the crate calls this once per transaction.
    fn sign_columns(&self, preimages: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
        preimages.iter().map(|p| self.sign_column(p)).collect()
    }

    /// Checks one signature. `sig` is the JSON the change carried; the
    /// crate's own signatures are the `sign_column` bytes as lowercase hex.
    /// Never called for a change without a signature: that is `Invalid`.
    fn verify_column(&self, preimage: &[u8], sig: &serde_json::Value) -> Verdict;

    fn author_id(&self) -> AuthorId;

    /// Whole-batch veto, unchanged.
    fn on_before_apply(&self, changes: &RemoteChanges) -> Result<()> { Ok(()) }
}
```

`verify_column` no longer returns `Result`: a provider that cannot decide
answers `Invalid`.

## Apply policy

```rust
pub trait ApplyPolicy {
    // … existing methods unchanged …

    /// One verdict per change of the batch, in order. Default: `Invalid`
    /// for every change, so a policy that does not verify refuses
    /// everything.
    fn verdicts(&mut self, changes: &RemoteChanges) -> Result<Vec<Verdict>> {
        Ok(vec![Verdict::Invalid; changes.len()])
    }
}
```

`SignatureApplyPolicy` implements `verdicts` through its provider; a
change without a signature is `Invalid` without asking the provider.

## Change

```rust
pub struct ColumnChange {
    pub table_name: String,
    pub row_pks: String,
    pub column_name: String,
    pub hlc_timestamp: String,       // decides the value, and is signed
    pub value: serde_json::Value,
    pub device_id: String,
    pub sig: Option<serde_json::Value>,
    /// HLC of the store that ships the change, when it differs from the
    /// change's own HLC (a resend). Decides delivery and progress only.
    /// Serialized as `deliveredAt`, only when set.
    pub delivered_at: Option<String>,
}

impl ColumnChange {
    /// `delivered_at` if set, otherwise `hlc_timestamp`.
    pub fn delivery_hlc(&self) -> &str;
}
```

A consumer that stores, relays or pages changes must keep `delivered_at`
and order and filter by `delivery_hlc()`.

## Outcome

```rust
pub enum RefusalReason {
    /// The group's hold scope is full (0.6). Progress stays below it.
    Limit,
    /// A change of the group has no valid signature: a security event.
    /// `change` is the first invalid batch index, or `None` for a stored
    /// group retried without a batch copy. Rejected delivery metadata does
    /// not advance its origin's progress.
    Signature { change: Option<usize> },
}

pub struct Refused {
    pub origin: Uuid,          // delivery origin
    pub hlc: String,           // delivery HLC
    pub scope: Option<String>,
    pub reason: RefusalReason,
}

pub enum HeldReason {
    // … 0.6 variants …
    UnknownSigner,
}

pub struct ApplyReport {
    // … 0.6 fields …
    pub refused_signature: usize,
}
```

`Error::SignatureVerificationFailed` is no longer returned by an apply.

## Retrying after the provider learns a signer

Unchanged API from 0.6: `Database::retry_held()`. Groups held as
`UnknownSigner` are verified again; a revoked signer is now `Invalid` and
the group is refused.

## Writing

No new call. Every write the crate commits is signed before `COMMIT`; a
statement on a raw connection is signed by its trigger. A provider error
fails the write. A commit with unsigned columns pending is vetoed, and the
caller sees SQLite's commit-hook error.

## Opening

`Database::open` runs the upgrade pass once (signs every value and held
group, queues every value for resend) and returns when it is complete. A
provider error fails the open.

## Test support

```rust
#[cfg(any(test, feature = "test-support"))]
pub struct NoopSignatureProvider;
```

Feature `test-support`: for consumers' dev-dependencies only.
