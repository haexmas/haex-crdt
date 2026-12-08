//! Every value a store ships carries a valid signature of its own write
//! (spec 003, US1-1 to US1-4, FR-001, FR-002, SC-001), whichever path wrote
//! it.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::params;
use serde_json::{Map, Value as JsonValue};

use super::super::*;
use super::{source, Fixture};
use crate::crdt::apply::column_sig_preimage;
use crate::crdt::columns::{COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE};
use crate::db::error::DatabaseError;
use crate::signature::{SignatureProvider, TestSigner, Verdict};
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);

fn allow_all() -> SqlGuard {
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

fn write(db: &Database, sql: &str) {
    db.write(|tx| tx.execute(sql, params![])).unwrap();
}

/// Everything the store would ship: every dirty table and the delete log.
fn shipped(db: &Database) -> Vec<ColumnChange> {
    let mut tables = db.scan_dirty_tables().unwrap();
    if !tables.iter().any(|t| t == DELETED_ROWS_TABLE) {
        tables.push(DELETED_ROWS_TABLE.to_string());
    }
    tables
        .iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, None, ScanFilters::default())
                .unwrap()
        })
        .collect()
}

/// Asserts that every shipped change verifies over its HLC and value, and
/// returns them.
fn assert_all_signed(db: &Database) -> Vec<ColumnChange> {
    let signer = TestSigner::new("vault");
    let changes = shipped(db);
    assert!(!changes.is_empty());
    for change in &changes {
        let sig = change.sig.as_ref().expect("every shipped column is signed");
        assert_eq!(
            signer.verify_column(&column_sig_preimage(change), sig),
            Verdict::Valid,
            "{change:?}"
        );
    }
    changes
}

fn sigs(db: &Database, id: &str) -> Map<String, JsonValue> {
    let raw: String = db
        .read(|conn| {
            Ok(conn
                .query_row(
                    &format!("SELECT {COLUMN_SIGS_COLUMN} FROM items WHERE id = ?1"),
                    [id],
                    |row| row.get(0),
                )
                .map_err(DatabaseError::from)?)
        })
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn inserts_updates_upserts_and_deletes_are_signed() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();

    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('b', 't', 'b')",
    );
    write(&db, "UPDATE items SET title = 't2' WHERE id = 'a'");
    // Sets a column to its current value: the upsert stamps it anyway.
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 'x', 'b') \
         ON CONFLICT (id) DO UPDATE SET body = excluded.body",
    );
    write(&db, "DELETE FROM items WHERE id = 'b'");

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.table_name == DELETED_ROWS_TABLE));
}

#[test]
fn an_update_leaves_the_signatures_of_the_other_columns_alone() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    let before = sigs(&db, "a");

    write(&db, "UPDATE items SET title = 't2' WHERE id = 'a'");

    let after = sigs(&db, "a");
    assert_eq!(after["body"], before["body"]);
    assert_ne!(after["title"], before["title"]);
    assert_all_signed(&db);
}

#[test]
fn guarded_writes_are_signed_in_both_modes() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();
    db.write_guarded(&allow_all(), |tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 't')", params![])
    })
    .unwrap();
    // Schema mode: the column added to an existing row gets a baseline HLC,
    // and its default is signed under it.
    let schema = GuardedWriteOptions {
        schema_mode: true,
        ..GuardedWriteOptions::default()
    };
    db.write_guarded_with(&allow_all(), schema, |tx| {
        tx.execute(
            "ALTER TABLE items ADD COLUMN status TEXT DEFAULT 'draft'",
            params![],
        )
    })
    .unwrap();

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.column_name == "status"));
}

#[test]
fn rows_a_migration_writes_are_signed() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    drop(db);

    // On the next open the HLC exists: the update fires the triggers, and
    // the inserted row is stamped and signed by the open's stamp pass.
    let config = DatabaseConfig {
        create_if_missing: false,
        migration_source: source(&[
            ITEMS,
            (
                "0002_seed",
                "UPDATE items SET body = 'migrated' WHERE id = 'a';\n\
                 --> statement-breakpoint\n\
                 INSERT INTO items (id, title) VALUES ('m', 'seeded');",
            ),
        ]),
        ..fx.config.clone()
    };
    let db = Database::open(config).unwrap();

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.row_pks.contains("\"m\"")));
    assert!(changes.iter().any(|c| c.value == "migrated"));
}

#[test]
fn rows_the_bootstrap_hook_writes_are_signed_by_the_stamp_pass() {
    struct Seeding(uuid::Uuid);
    impl crate::DatabaseBootstrap for Seeding {
        fn bootstrap(&self, tx: &rusqlite::Transaction<'_>) -> crate::Result<uuid::Uuid> {
            tx.execute(
                "INSERT INTO items (id, title) VALUES ('boot', 'seeded')",
                [],
            )
            .map_err(DatabaseError::from)?;
            Ok(self.0)
        }
    }
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    fx.config.bootstrap = Arc::new(Seeding(uuid::Uuid::new_v4()));
    let db = Database::open(fx.config).unwrap();

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.row_pks.contains("boot")));
}

#[cfg(feature = "raw-connection")]
#[test]
fn an_autocommit_statement_on_the_raw_connection_is_signed() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );

    db.with_connection(|conn| {
        conn.execute("UPDATE items SET body = 'raw' WHERE id = 'a'", [])
            .map_err(DatabaseError::from)?;
        Ok(())
    })
    .unwrap();

    let changes = assert_all_signed(&db);
    assert!(changes.iter().any(|c| c.value == "raw"));
}

#[test]
fn a_statement_that_fails_after_stamping_a_new_column_leaves_the_write_committable() {
    const CHECKED: (&str, &str) = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, \
         body TEXT CHECK (length(body) <= 3));",
    );
    let fx = Fixture::with_source(source(&[CHECKED]));
    let db = Database::open(fx.config.clone()).unwrap();
    // A row that arrived with its title only: no HLC for `body` yet.
    let hlc = crate::crdt::hlc::HlcService::new_with_uuid(uuid::Uuid::new_v4())
        .new_timestamp()
        .unwrap()
        .to_string();
    let title = super::signed(ColumnChange {
        table_name: "items".into(),
        row_pks: r#"{"id":"a"}"#.into(),
        column_name: "title".into(),
        hlc_timestamp: hlc,
        value: serde_json::json!("t"),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    });
    db.apply_remote_changes(vec![title]).unwrap();
    write(&db, "INSERT INTO items (id, title) VALUES ('b', 't')");

    // The trigger stamps `a`'s body, then `b` fails its check and SQLite
    // takes the statement back; the caller goes on and commits.
    db.write(|tx| {
        let failed = tx.execute(
            "UPDATE items SET body = CASE id WHEN 'a' THEN 'ok' ELSE 'too long' END",
            params![],
        );
        assert!(failed.is_err());
        tx.execute("UPDATE items SET title = 'u' WHERE id = 'b'", params![])
    })
    .unwrap();

    assert_all_signed(&db);
}
