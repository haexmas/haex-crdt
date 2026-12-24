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

// SQLite keeps the changes of some failed statements; whatever a write then
// commits must be signed.

#[test]
fn a_statement_failing_with_or_fail_commits_no_unsigned_row() {
    let (_tmp, db, _) = open();
    let result = db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('y', 'y')", params![])?;
        let failed = tx.execute(
            "INSERT OR FAIL INTO items (id, title) VALUES ('a', 'a'), ('b', 'y')",
            params![],
        );
        assert!(failed.is_err(), "{failed:?}");
        Ok(())
    });

    if result.is_ok() {
        assert_all_signed(&db);
    }
}

#[test]
fn a_returning_statement_whose_rows_fail_to_map_commits_no_unsigned_value() {
    let (_tmp, db, _) = open();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('a', 'a', 'x')",
            params![],
        )
    })
    .unwrap();

    let result = db.write(|tx| {
        // The id is text, so mapping the returned row fails.
        let failed = tx.query_map(
            "UPDATE items SET body = 'changed' RETURNING id",
            params![],
            |row| row.get::<_, i64>(0),
        );
        assert!(failed.is_err(), "{failed:?}");
        Ok(())
    });

    if result.is_ok() {
        assert_all_signed(&db);
    }
}

// The counterpart: what SQLite did undo must not stay pending, also for a
// column of a row an earlier statement left pending.
#[test]
fn a_failed_statement_keeps_nothing_for_the_rows_it_left_alone() {
    let (_tmp, db, _) = open();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('a', 'a', 'x'), ('b', 'b', 'x')",
            params![],
        )
    })
    .unwrap();

    db.write(|tx| {
        tx.execute("UPDATE items SET body = 'first' WHERE id = 'a'", params![])?;
        // 'a' is changed and kept by OR FAIL, 'b' collides on its title.
        let failed = tx.execute("UPDATE OR FAIL items SET title = 'same'", params![]);
        assert!(failed.is_err(), "{failed:?}");
        let failed = tx.execute(
            "INSERT INTO items (id, title) VALUES ('c', 'same')",
            params![],
        );
        assert!(failed.is_err(), "{failed:?}");
        Ok(())
    })
    .unwrap();

    let changes = assert_all_signed(&db);
    assert!(!changes.iter().any(|c| c.row_pks.contains("\"c\"")));
}
