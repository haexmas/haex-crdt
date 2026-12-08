//! A deterministic signature provider for tests (spec 003, R11).
//!
//! Not cryptography: a signature is the signer's key followed by SHA-256
//! over the key and the signed data, so anyone who knows a key can forge
//! for it. It exists so tests can run every path with real, checkable
//! signatures, and can make a signer unknown or revoked on purpose.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value as JsonValue;
use sha2::{Digest, Sha256};

use crate::db::core::value::decode_hex;
use crate::error::Result;
use crate::signature::{AuthorId, SignatureProvider, Verdict};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Membership {
    Member,
    Revoked,
}

/// The signers a group of test stores knows, shared between them like the
/// member list of a vault.
type TestRegistry = Arc<Mutex<HashMap<String, Membership>>>;

/// A deterministic test provider. See the module docs.
#[derive(Clone)]
pub struct TestSigner {
    key: String,
    registry: TestRegistry,
}

impl TestSigner {
    /// A signer with its own registry, in which only `key` is a member.
    pub fn new(key: &str) -> Self {
        let registry: TestRegistry = Arc::default();
        registry
            .lock()
            .expect("test registry")
            .insert(key.to_string(), Membership::Member);
        Self {
            key: key.to_string(),
            registry,
        }
    }

    /// Another member of this signer's registry, signing with `key`.
    pub fn member(&self, key: &str) -> Self {
        self.learn(key);
        Self {
            key: key.to_string(),
            registry: Arc::clone(&self.registry),
        }
    }

    /// Makes `key` a member of this signer's registry.
    pub fn learn(&self, key: &str) {
        self.set(key, Membership::Member);
    }

    /// Revokes `key` in this signer's registry.
    pub fn revoke(&self, key: &str) {
        self.set(key, Membership::Revoked);
    }

    fn set(&self, key: &str, membership: Membership) {
        self.registry
            .lock()
            .expect("test registry")
            .insert(key.to_string(), membership);
    }

    fn mac(key: &str, preimage: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update((key.len() as u32).to_be_bytes());
        hasher.update(key.as_bytes());
        hasher.update(preimage);
        hasher.finalize().into()
    }
}

impl SignatureProvider for TestSigner {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        let mut signature = Vec::with_capacity(1 + self.key.len() + 32);
        signature.push(self.key.len() as u8);
        signature.extend_from_slice(self.key.as_bytes());
        signature.extend_from_slice(&Self::mac(&self.key, preimage));
        Ok(signature)
    }

    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict {
        let Some(bytes) = sig.as_str().and_then(decode_hex) else {
            return Verdict::Invalid;
        };
        let Some((&key_len, rest)) = bytes.split_first() else {
            return Verdict::Invalid;
        };
        let key_len = usize::from(key_len);
        if rest.len() != key_len + 32 {
            return Verdict::Invalid;
        }
        let Ok(key) = std::str::from_utf8(&rest[..key_len]) else {
            return Verdict::Invalid;
        };
        if rest[key_len..] != Self::mac(key, preimage) {
            return Verdict::Invalid;
        }
        match self.registry.lock().expect("test registry").get(key) {
            Some(Membership::Member) => Verdict::Valid,
            Some(Membership::Revoked) => Verdict::Invalid,
            None => Verdict::UnknownSigner,
        }
    }

    fn author_id(&self) -> AuthorId {
        AuthorId(self.key.clone())
    }
}
