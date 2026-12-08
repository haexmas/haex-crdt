//! A write the provider cannot sign does not happen (spec 003, US1-5,
//! FR-003).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::params;
use serde_json::Value as JsonValue;

use super::super::*;
use super::{source, Fixture};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::{AuthorId, SignatureProvider, TestSigner, Verdict};
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

/// Signs like the test signer until `fail` is set, then fails or returns
/// empty signatures.
pub(super) struct Flaky {
    inner: TestSigner,
    pub(super) fail: AtomicBool,
    empty: bool,
}

impl Flaky {
    pub(super) fn new(empty: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: TestSigner::new("vault"),
            fail: AtomicBool::new(false),
            empty,
        })
    }
}

impl SignatureProvider for Flaky {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        if !self.fail.load(Ordering::SeqCst) {
            return self.inner.sign_column(preimage);
        }
        if self.empty {
            return Ok(Vec::new());
        }
        Err(DatabaseError::ValidationError {
            reason: "key locked".to_string(),
        }
        .into())
    }
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict {
        self.inner.verify_column(preimage, sig)
    }
    fn author_id(&self) -> AuthorId {
        self.inner.author_id()
    }
}

fn open_with(provider: Arc<Flaky>) -> (Fixture, Database) {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    fx.config.signature_provider = provider;
    let db = Database::open(fx.config.clone()).unwrap();
    (fx, db)
}

fn count(db: &Database, sql: &str) -> i64 {
    db.read(|conn| {
        Ok(conn
            .query_row(sql, [], |r| r.get(0))
            .map_err(DatabaseError::from)?)
    })
    .unwrap()
}

fn assert_untouched(db: &Database) {
    assert_eq!(count(db, "SELECT COUNT(*) FROM items"), 0);
    assert_eq!(
        count(
            db,
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'")
        ),
        0
    );
}

#[test]
fn a_provider_error_fails_the_write_and_leaves_nothing_behind() {
    let provider = Flaky::new(false);
    let (_fx, db) = open_with(Arc::clone(&provider));
    provider.fail.store(true, Ordering::SeqCst);

    let err = db
        .write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 't')", params![]))
        .unwrap_err();

    assert!(err.to_string().contains("key locked"), "{err}");
    assert_untouched(&db);
}

#[test]
fn an_empty_signature_fails_the_write() {
    let provider = Flaky::new(true);
    let (_fx, db) = open_with(Arc::clone(&provider));
    provider.fail.store(true, Ordering::SeqCst);

    let err = db
        .write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 't')", params![]))
        .unwrap_err();

    assert!(err.to_string().contains("empty signature"), "{err}");
    assert_untouched(&db);
}

#[test]
fn a_caught_rename_signing_error_rolls_back_the_rename_and_its_triggers() {
    let provider = Flaky::new(false);
    let (_fx, db) = open_with(Arc::clone(&provider));
    db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 't')", params![])?;
        Ok(())
    })
    .unwrap();
    provider.fail.store(true, Ordering::SeqCst);

    db.write(|tx| {
        let err = tx
            .execute("ALTER TABLE items RENAME TO things", params![])
            .unwrap_err();
        assert!(err.to_string().contains("key locked"), "{err}");
        // A caller may handle the statement error and continue the write.
        Ok(())
    })
    .unwrap();

    let tables = db
        .read(|conn| {
            conn.query_map(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('items', 'things') ORDER BY name",
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(crate::error::Error::from)
        })
        .unwrap();
    assert_eq!(tables, vec!["items"]);
    let changes = db
        .scan_table_for_local_changes("items", None, crate::ScanFilters::default())
        .unwrap();
    assert!(!changes.is_empty());
    assert!(changes.iter().all(super::resend_support::verifies));
}

#[cfg(feature = "raw-connection")]
#[test]
fn a_provider_error_fails_an_autocommit_statement_on_the_raw_connection() {
    let provider = Flaky::new(false);
    let (_fx, db) = open_with(Arc::clone(&provider));
    provider.fail.store(true, Ordering::SeqCst);

    let result = db.with_connection(|conn| {
        conn.execute(
            &format!(
                "INSERT INTO items (id, title, {}) VALUES ('a', 't', {}())",
                crate::crdt::columns::HLC_TIMESTAMP_COLUMN,
                crate::crdt::columns::HLC_FUNCTION_NAME
            ),
            [],
        )
        .map_err(DatabaseError::from)?;
        Ok(())
    });

    let err = result.unwrap_err();
    assert!(err.to_string().contains("key locked"), "{err}");
    assert_untouched(&db);
}
