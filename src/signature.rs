use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::crdt::scanner::ColumnChange;
use crate::error::{Error, Result};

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
/// # Trust contract (plan §4.2)
///
/// - `apply_remote_changes` has a two-stage apply path. First a
///   pre-transaction preflight — identifier safety, clock drift, this
///   trait's [`SignatureProvider::on_before_apply`] hook, then per-column signature
///   verification — runs to completion with **no transaction open**; an
///   `Err` from any of it means nothing was written, with no rollback
///   involved. Only then are the writes applied, inside a single
///   `IMMEDIATE` transaction that rolls back as a unit if a write fails.
///   A later HLC-advance error can occur after that transaction commits; in
///   that case the returned `Err` does not mean that the batch was not applied.
/// - This crate does not decide whether an empty (or absent) signature is
///   acceptable. That is the provider's policy.
/// - The `sig` argument to [`SignatureProvider::verify_column`] is the **raw JSON** the change
///   carried through the wire, exactly as the scanner emitted it on the
///   sender side (see [`ColumnChange::sig`]). The provider owns the shape
///   end-to-end and decodes it internally.
/// - **Consumers using [`NoopSignatureProvider`] MUST deliver remote changes
///   over an already-authenticated transport.** The no-op provider performs
///   no transport attestation. haex-vault 2.x uses an MLS group; haex-vault 3.x v1
///   uses an authenticated iroh channel between attested devices.
pub trait SignatureProvider: Send + Sync {
    /// Sign a canonical preimage for a local column write. Called by the
    /// consumer-side sign-on-write path (haex-vault's `column_sig` module);
    /// the returned bytes are the provider's business, but must round-trip
    /// through the same provider's [`SignatureProvider::verify_column`] on the receiving side.
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>>;

    /// Encode bytes returned by [`Self::sign_column`] in the JSON shape this
    /// provider stores in `ColumnChange::sig`. The default is lowercase hex;
    /// providers using another wire shape can override it.
    fn encode_column_signature(&self, signature: &[u8]) -> Result<JsonValue> {
        Ok(JsonValue::String(
            signature.iter().map(|byte| format!("{byte:02x}")).collect(),
        ))
    }

    /// Re-sign a value whose HLC changed during delete-conflict recovery.
    /// Providers with author or scope data inside the old JSON signature can
    /// override this to preserve their own metadata while attesting the new
    /// preimage. The default signs as this provider and encodes the bytes.
    fn resign_column(&self, preimage: &[u8], _existing_signature: &JsonValue) -> Result<JsonValue> {
        let signature = self.sign_column(preimage)?;
        if signature.is_empty() {
            return Err(crate::db::error::DatabaseError::ValidationError {
                reason: "signature provider returned no signature while re-signing a CRDT value"
                    .to_string(),
            }
            .into());
        }
        self.encode_column_signature(&signature)
    }

    /// Verify a column change's signature against its preimage. Called by
    /// [`crate::crdt::apply::apply_remote_changes`] during the preflight
    /// pass — before any write, and before the apply transaction is opened.
    /// `sig` is the raw JSON the change carried through the wire (the same
    /// value that [`ColumnChange::sig`] would carry on the scanner side).
    ///
    /// Called only for changes whose `sig` is `Some(_)`, in batch order, and
    /// only until the first failure. Returning `Err` refuses the whole batch
    /// as [`crate::error::Error::SignatureVerificationFailed`]; because no
    /// transaction is open yet, nothing was written and nothing is rolled
    /// back.
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Result<()>;

    /// The identity the provider uses for its own signed writes. Independent
    /// of any peer's author — not passed to [`SignatureProvider::verify_column`].
    fn author_id(&self) -> AuthorId;

    /// Row-level / batch-level policy hook — the place for batch
    /// authorization, quota, or space-membership checks.
    ///
    /// Called by [`crate::crdt::apply::apply_remote_changes`] **before the
    /// apply transaction is opened**, after the crate's own identifier and
    /// clock-drift checks and before the per-column signature pass. It is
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

/// No-op provider. Signs with empty payloads; accepts absent or JSON-`null`
/// signatures and rejects everything else. See the trust contract on
/// [`SignatureProvider`] — this provider requires an already-authenticated
/// transport.
pub struct NoopSignatureProvider;

impl SignatureProvider for NoopSignatureProvider {
    fn sign_column(&self, _preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }

    fn verify_column(&self, _preimage: &[u8], sig: &JsonValue) -> Result<()> {
        // The apply pipeline only calls `verify_column` for changes whose
        // `sig` field is `Some(_)`. Reaching this method with a JSON-null
        // means the peer explicitly sent a null-payload signature; treat it
        // the same as an absent one (accept). Anything else is rejected.
        if sig.is_null() {
            Ok(())
        } else {
            Err(Error::UnexpectedSignatureUnderNoop)
        }
    }

    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

#[cfg(test)]
mod tests;
