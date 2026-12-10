//! A statement that fails inside a write leaves the pending signatures as
//! it found them, and the write goes on (spec 006, US2, FR-002, FR-004).

use std::sync::{Arc, Mutex};

use rusqlite::params;
use serde_json::Value as JsonValue;

use super::super::*;
use super::signed_writes::{assert_all_signed, sigs};
use super::{source, Fixture};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::{AuthorId, SignatureProvider, TestSigner, Verdict};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT UNIQUE, body TEXT);",
);

/// Signs like the test signer and keeps every preimage it signed. The test
/// signer gives the same bytes for the same preimage, so a column signed
/// again unchanged shows only here.
struct Recording {
    inner: TestSigner,
    signed: Mutex<Vec<Vec<u8>>>,
}

impl Recording {
    /// Whether a preimage of row `id` was signed since the last call.
    fn signed_row(&self, id: &str) -> bool {
        let key = format!(r#"{{"id":"{id}"}}"#);
        std::mem::take(&mut *self.signed.lock().unwrap())
            .iter()
            .any(|preimage| {
                preimage
                    .windows(key.len())
                    .any(|window| window == key.as_bytes())
            })
    }
}

impl SignatureProvider for Recording {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        self.signed.lock().unwrap().push(preimage.to_vec());
        self.inner.sign_column(preimage)
    }
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict {
        self.inner.verify_column(preimage, sig)
    }
    fn author_id(&self) -> AuthorId {
        self.inner.author_id()
    }
}

fn open() -> (tempfile::TempDir, Database, Arc<Recording>) {
    let recording = Arc::new(Recording {
        inner: TestSigner::new("vault"),
        signed: Mutex::new(Vec::new()),
    });
    let Fixture {
        _tmp, mut config, ..
    } = Fixture::with_source(source(&[ITEMS]));
    config.signature_provider = recording.clone();
    (_tmp, Database::open(config).unwrap(), recording)
}

fn body(db: &Database, id: &str) -> Option<String> {
    db.read(|conn| {
        Ok(conn
            .query_row("SELECT body FROM items WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .map_err(DatabaseError::from)?)
    })
    .unwrap()
}

#[test]
fn a_statement_failing_after_its_triggers_stamped_signs_nothing_of_it() {
    let (_tmp, db, recording) = open();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('a', 'a', 'x'), ('y', 'y', 'x')",
            params![],
        )
    })
    .unwrap();
    let a_before = sigs(&db, "a");
    assert!(recording.signed_row("a"));

    db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('b', 'b')", params![])?;
        tx.execute("INSERT INTO items (id, title) VALUES ('c', 'c')", params![])?;
        // Row by row: `a` (not pending yet) and `b` (pending) get their body
        // stamped, then `c` takes the title of `y` and the statement fails.
        let failed = tx.execute(
            "UPDATE items SET body = 'changed', \
             title = CASE id WHEN 'c' THEN 'y' ELSE title END \
             WHERE id IN ('a', 'b', 'c')",
            params![],
        );
        assert!(failed.is_err(), "{failed:?}");
        tx.execute("INSERT INTO items (id, title) VALUES ('d', 'd')", params![])
    })
    .unwrap();

    assert!(
        !recording.signed_row("a"),
        "the rolled-back stamp of `a` is not signed"
    );
    assert_eq!(body(&db, "a").as_deref(), Some("x"));
    assert_eq!(body(&db, "b"), None);
    assert_eq!(sigs(&db, "a"), a_before);
    assert_all_signed(&db);
}

#[test]
fn a_failed_schema_statement_leaves_the_pending_signatures_and_the_write_goes_on() {
    let (_tmp, db, _) = open();
    db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 'a')", params![])?;
        let failed = tx.execute(
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL)",
            params![],
        );
        assert!(failed.is_err(), "{failed:?}");
        tx.execute("INSERT INTO items (id, title) VALUES ('b', 'b')", params![])
    })
    .unwrap();

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.row_pks.contains("\"b\"")));
}
