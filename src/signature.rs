use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::crdt::scanner::ColumnChange;
use crate::error::Result;

/// A provider's answer for one column signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// The signature matches its signed data, and its signer belongs to
    /// the vault.
    Valid,
    /// The signature names a signer the provider does not know (yet).
    UnknownSigner,
    /// The signature does not match, cannot be read, or its signer was
    /// revoked.
    Invalid,
}

/// Opaque author identity a provider may attach to its own signed writes.
/// Treated as an opaque string by this crate; the consumer decides the shape
/// (a DID, a device pubkey, a UCAN principal).
///
/// The apply pipeline does **not** pass this to `verify_column` — a peer's
/// author lives inside the opaque `sig: JsonValue` on the incoming
/// [`ColumnChange`], and the provider extracts it itself when verifying.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AuthorId(pub String);

impl AuthorId {
    pub fn anonymous() -> Self {
        AuthorId(String::new())
    }
}

/// Payload handed to `apply_remote_changes`. A flat list of column-level
/// changes; the apply engine groups by transaction-HLC internally.
///
/// This is a type alias over [`ColumnChange`] so the same record travels
/// scanner → wire → apply without shape shifts. The `sig: Option<JsonValue>`
/// stays opaque to the crate — consumers who need per-column signatures
/// carry their own wire shape end-to-end and decode it inside their
/// [`SignatureProvider`].
pub type RemoteChanges = Vec<ColumnChange>;

/// Signs and verifies per-column CRDT payloads. Provides a batch-level
/// policy hook that runs before the apply transaction is opened.
///
/// Every store needs a provider that really signs: there is no switch that
/// turns signing off in an application build. The no-op provider exists
/// only with the `test-support` feature, for a consumer's dev-dependencies:
///
#[cfg_attr(
    not(feature = "test-support"),
    doc = "```compile_fail
let provider = haex_crdt::NoopSignatureProvider;
```"
)]
#[cfg_attr(
    feature = "test-support",
    doc = "```
let provider = haex_crdt::NoopSignatureProvider;
```"
)]
///
/// # What is signed
///
/// One signature per column change, over its signed data
/// ([`crate::column_sig_preimage_from_parts`]): the table, the row's
/// canonical key ([`ColumnChange::row_pks`]), the column, the change's own
/// HLC and its value, each length-prefixed. The delivery stamp
/// ([`ColumnChange::delivered_at`]) is not signed: it decides only when a
/// change is delivered, never which value wins.
///
/// # Local signatures
///
/// The crate stores what [`SignatureProvider::sign_column`] or
/// [`SignatureProvider::sign_columns`] returned as a lowercase hex string,
/// in the row's signature map under the column's name. The scanner ships
/// that string unchanged as [`ColumnChange::sig`], and a resend forwards it
/// unchanged, so `verify_column` on the receiving side gets the same JSON
/// string the signing store wrote. A provider whose signatures are not
/// bytes can still encode them as bytes; the crate never reads them.
///
/// # Verdicts
///
/// [`SignatureProvider::verify_column`] answers one of three
/// [`Verdict`]s: `Valid` applies the change, `UnknownSigner` holds its
/// group until the provider knows the signer, and `Invalid` refuses its
/// group. A change without a signature, or with a JSON `null`, is invalid
/// without asking the provider.
///
/// # Trust contract (plan §4.2)
///
/// - `apply_remote_changes` has a two-stage apply path. First a
///   pre-transaction preflight — identifier safety, clock drift, this
///   trait's [`SignatureProvider::on_before_apply`] hook — runs to
///   completion with **no transaction open**; an `Err` from any of it means
///   nothing was written, with no rollback involved. Then every change is
///   verified, still before the transaction: a transaction group with a
///   change that is not [`Verdict::Valid`] is refused
///   ([`crate::RefusalReason::Signature`]) or, for a signer the provider
///   does not know yet, held ([`crate::HeldReason::UnknownSigner`]) — the
///   rest of the batch applies. Only then are the writes applied, inside a
///   single `IMMEDIATE` transaction that rolls back as a unit if a write
///   fails. A later HLC-advance error can occur after that transaction
///   commits; in that case the returned `Err` does not mean that the batch
///   was not applied.
/// - A change without a signature is invalid; the provider is not asked.
/// - Every local write is signed before it commits (spec 003): the crate
///   calls [`SignatureProvider::sign_columns`] or
///   [`SignatureProvider::sign_column`], and a provider error fails the
///   write.
/// - The `sig` argument to [`SignatureProvider::verify_column`] is the **raw JSON** the change
///   carried through the wire, exactly as the scanner emitted it on the
///   sender side (see [`ColumnChange::sig`]). The provider owns the shape
///   end-to-end and decodes it internally.
/// - `NoopSignatureProvider` exists only for tests (feature `test-support`):
///   it performs no attestation at all.
pub trait SignatureProvider: Send + Sync {
    /// Sign the signed data of one column a local write stamped. The crate
    /// calls it from the CRDT trigger for a statement outside a transaction
    /// it opened (a raw connection), and through
    /// [`SignatureProvider::sign_columns`] otherwise. The returned bytes are
    /// the provider's business, stored as lowercase hex, but must not be
    /// empty and must round-trip through the same provider's
    /// [`SignatureProvider::verify_column`] on the receiving side. An `Err`
    /// fails the write.
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>>;

    /// Sign several preimages at once, in order. The crate calls this once
    /// per transaction for the columns the transaction stamped, so a
    /// provider can unlock a key once or use a batch interface. The default
    /// signs each preimage with [`SignatureProvider::sign_column`]. For
    /// [`PARALLEL_SIGNING_THRESHOLD`] preimages or more on a device with
    /// several cores, it does so on several threads at once, each signing a
    /// contiguous part; the result is in the order of the preimages, and
    /// when signing fails the error of the earliest failing part is
    /// returned. A provider that must not be called from several threads at
    /// once overrides this method.
    fn sign_columns(&self, preimages: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
        sign_each(self, preimages)
    }

    /// Check a column change's signature against its preimage. Called by
    /// [`crate::crdt::apply::apply_remote_changes`] before any write and
    /// before the apply transaction is opened, and again for a held group
    /// when held groups are retried.
    /// `sig` is the raw JSON the change carried through the wire (the same
    /// value that [`ColumnChange::sig`] would carry on the scanner side).
    ///
    /// Answers [`Verdict::Valid`] for a matching signature of a signer that
    /// belongs to the vault, [`Verdict::UnknownSigner`] for a signer the
    /// provider does not know (yet), and [`Verdict::Invalid`] for anything
    /// else, including a revoked signer or a signature it cannot read.
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict;

    /// The identity the provider uses for its own signed writes. Independent
    /// of any peer's author — not passed to [`SignatureProvider::verify_column`].
    fn author_id(&self) -> AuthorId;

    /// Row-level / batch-level policy hook — the place for batch
    /// authorization, quota, or space-membership checks.
    ///
    /// Called by [`crate::crdt::apply::apply_remote_changes`] **before the
    /// apply transaction is opened**, after the crate's own identifier and
    /// clock-drift checks and before the per-column verification. It is
    /// deliberately ahead of that pass so a whole-batch veto costs no
    /// per-column crypto.
    ///
    /// Returning `Err` refuses the entire batch and that error reaches the
    /// caller unchanged. Since no transaction exists yet, nothing was
    /// written and there is no rollback — do not rely on transactional
    /// rollback to undo work done inside this hook, and do not expect to
    /// observe in-transaction state from it. The `&Connection` is not
    /// offered here for the same reason.
    fn on_before_apply(&self, changes: &RemoteChanges) -> Result<()> {
        let _ = changes;
        Ok(())
    }
}

/// From this many preimages on, the default
/// [`SignatureProvider::sign_columns`] signs on several threads.
pub const PARALLEL_SIGNING_THRESHOLD: usize = 256;

/// The default of [`SignatureProvider::sign_columns`]: below the threshold or
/// on one core on the calling thread, otherwise one scoped thread per
/// contiguous part, joined in order (spec 009, research R4). A part no thread
/// could be started for is signed on the calling thread, in its place.
///
/// Every started thread is joined before the result is returned. The error
/// of the earliest failing part wins; a thread's panic is resumed unless an
/// earlier part failed, and no part after a failed one is signed on the
/// calling thread.
fn sign_each<P: SignatureProvider + ?Sized>(
    provider: &P,
    preimages: &[Vec<u8>],
) -> Result<Vec<Vec<u8>>> {
    let sign = |part: &[Vec<u8>]| -> Result<Vec<Vec<u8>>> {
        part.iter()
            .map(|preimage| provider.sign_column(preimage))
            .collect()
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if preimages.len() < PARALLEL_SIGNING_THRESHOLD || threads == 1 {
        return sign(preimages);
    }
    /// A part signed on its own thread, or on the calling thread because
    /// no thread could be started for it.
    enum Part<'s, T> {
        Spawned(std::thread::ScopedJoinHandle<'s, T>),
        Here(&'s [Vec<u8>]),
    }
    let part = preimages.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let mut spawning = true;
        let parts: Vec<_> = preimages
            .chunks(part)
            .map(|part| {
                if spawning {
                    match std::thread::Builder::new().spawn_scoped(scope, move || sign(part)) {
                        Ok(handle) => return Part::Spawned(handle),
                        Err(_) => spawning = false,
                    }
                }
                Part::Here(part)
            })
            .collect();
        let mut signatures = Vec::with_capacity(preimages.len());
        let mut failed = None;
        for part in parts {
            let signed = match part {
                Part::Spawned(handle) => match handle.join() {
                    Ok(signed) => signed,
                    Err(panic) if failed.is_none() => std::panic::resume_unwind(panic),
                    Err(_) => continue,
                },
                Part::Here(_) if failed.is_some() => continue,
                Part::Here(part) => sign(part),
            };
            match signed {
                Ok(part) if failed.is_none() => signatures.extend(part),
                Ok(_) => {}
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(signatures),
        }
    })
}

/// No-op provider, for tests only (feature `test-support`). It returns an
/// empty signature, which the crate refuses, so a write through it fails;
/// it answers `Valid` for a JSON-`null` signature and `Invalid` for every
/// other. Use it to test what happens around verification, and
/// [`TestSigner`] for anything that writes.
#[cfg(any(test, feature = "test-support"))]
pub struct NoopSignatureProvider;

#[cfg(any(test, feature = "test-support"))]
impl SignatureProvider for NoopSignatureProvider {
    fn sign_column(&self, _preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }

    fn verify_column(&self, _preimage: &[u8], sig: &JsonValue) -> Verdict {
        // The apply pipeline only calls `verify_column` for changes whose
        // `sig` field is `Some(_)`. Reaching this method with a JSON-null
        // means the peer explicitly sent a null-payload signature; treat it
        // the same as an absent one (accept). Anything else is rejected.
        if sig.is_null() {
            Verdict::Valid
        } else {
            Verdict::Invalid
        }
    }

    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

#[cfg(any(test, feature = "test-support"))]
mod test_signer;
#[cfg(any(test, feature = "test-support"))]
pub use test_signer::TestSigner;

#[cfg(test)]
mod tests;
