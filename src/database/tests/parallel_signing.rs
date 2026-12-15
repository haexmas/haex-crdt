//! A commit large enough to be signed on several threads stores what one
//! thread would, and a provider with its own batch signing is still called
//! once with the whole commit (spec 009, US2, FR-006, FR-007, SC-003).

use std::sync::{Arc, Mutex};

use rusqlite::params;
use serde_json::Value as JsonValue;

use super::super::*;
use super::signed_writes::assert_all_signed;
use super::{source, Fixture};
use crate::error::Result;
use crate::signature::{
    AuthorId, SignatureProvider, TestSigner, Verdict, PARALLEL_SIGNING_THRESHOLD,
};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);

/// Rows enough for more columns than the threshold.
fn rows() -> usize {
    PARALLEL_SIGNING_THRESHOLD
}

fn write_rows(db: &Database) {
    db.write(|tx| {
        (0..rows()).try_for_each(|n| {
            tx.execute(
                "INSERT INTO items (id, title, body) VALUES (?1, ?2, ?3)",
                params![format!("r{n}"), "t", n.to_string()],
            )
            .map(|_| ())
        })
    })
    .unwrap();
}

/// SC-003: every stored signature is the test signer's signature of the
/// column as the row holds it, also when the commit is signed on several
/// threads.
#[test]
fn a_commit_signed_on_several_threads_stores_the_signers_signatures() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    write_rows(&db);
    let changes = assert_all_signed(&db);
    assert_eq!(changes.len(), 2 * rows());
    let signer = TestSigner::new("vault");
    for change in &changes {
        let preimage = crate::crdt::apply::column_sig_preimage(change);
        let expected = super::hex(&signer.sign_column(&preimage).unwrap());
        assert_eq!(change.sig, Some(JsonValue::String(expected)), "{change:?}");
    }
}

/// Signs like the test signer through its own `sign_columns`, and notes
/// the size of every batch.
struct Batching {
    inner: TestSigner,
    batches: Mutex<Vec<usize>>,
}

impl SignatureProvider for Batching {
    fn sign_column(&self, _preimage: &[u8]) -> Result<Vec<u8>> {
        panic!("a provider with its own batch signing is asked through sign_columns")
    }
    fn sign_columns(&self, preimages: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
        self.batches.lock().unwrap().push(preimages.len());
        preimages
            .iter()
            .map(|preimage| self.inner.sign_column(preimage))
            .collect()
    }
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict {
        self.inner.verify_column(preimage, sig)
    }
    fn author_id(&self) -> AuthorId {
        self.inner.author_id()
    }
}

/// US2-4: an overriding provider is called once per commit with all its
/// columns.
#[test]
fn a_provider_with_its_own_batch_signing_is_called_once_per_commit() {
    let batching = Arc::new(Batching {
        inner: TestSigner::new("vault"),
        batches: Mutex::new(Vec::new()),
    });
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    fx.config.signature_provider = batching.clone();
    let db = Database::open(fx.config.clone()).unwrap();
    batching.batches.lock().unwrap().clear();
    write_rows(&db);
    assert_eq!(*batching.batches.lock().unwrap(), [2 * rows()]);
    assert_all_signed(&db);
}
