//! Signing around a guarded write (spec 003): the caller's SQL cannot call
//! the signing function, and a write followed by a schema change of its
//! table still commits with every shipped column signed.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::params;

use super::super::*;
use super::{source, Fixture};
use crate::crdt::scanner::ScanFilters;
use crate::error::Error;

const ITEMS: &str = "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, note TEXT);";

const SCHEMA: GuardedWriteOptions = GuardedWriteOptions {
    schema_mode: true,
    local: false,
};

fn open() -> (Fixture, Database) {
    let fx = Fixture::with_source(source(&[("0001_items", ITEMS)]));
    let db = Database::open(fx.config.clone()).unwrap();
    (fx, db)
}

fn allow_all() -> SqlGuard {
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

/// Runs each statement in one guarded write in schema mode.
fn run(db: &Database, statements: &[&str]) -> crate::Result<()> {
    db.write_guarded_with(&allow_all(), SCHEMA, |tx| {
        for sql in statements {
            tx.execute(sql, params![])?;
        }
        Ok(())
    })
}

#[test]
fn the_callers_sql_cannot_call_the_signing_function() {
    let (_fx, db) = open();
    let sign = "SELECT haex_sign_column('items', 'body', '1/aa', 'forged', 'id', 's')";
    // SQLite reports a denied function as a plain error, not as a denial.
    let refused = |err: Error| format!("{err:?}").contains("not authorized to use function");

    let err = db
        .write_guarded(&allow_all(), |tx| {
            tx.query_with_columns(sign, &[], |row| row.get::<_, Option<String>>(0))?;
            Ok(())
        })
        .unwrap_err();
    assert!(refused(err), "guarded write");

    let err = db
        .read_guarded(&allow_all(), |conn| {
            conn.query_with_columns(sign, [], |row| row.get::<_, Option<String>>(0))?;
            Ok(())
        })
        .unwrap_err();
    assert!(refused(err), "guarded read");

    let err = db
        .read(|conn| Ok(conn.query_row(sign, [], |row| row.get::<_, Option<String>>(0))?))
        .unwrap_err();
    assert!(refused(err), "read");

    let err = db
        .write_guarded(&allow_all(), |tx| {
            tx.execute(
                "CREATE VIEW z_dirty_probe AS SELECT haex_sign_column('items', 'body', '1/aa', 'forged', 'id', 's') AS sig",
                &[],
            )?;
            Ok(())
        })
        .unwrap_err();
    assert!(format!("{err:?}").contains("reserved CRDT trigger prefix"));

    // The triggers of a guarded write still sign.
    run(&db, &["INSERT INTO items (id, body) VALUES ('a', 'b')"]).unwrap();
    assert!(!db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap()
        .is_empty());
}

#[test]
fn a_write_followed_by_a_schema_change_of_its_table_commits() {
    for (change, table) in [
        ("ALTER TABLE items RENAME TO things", Some("things")),
        ("ALTER TABLE items DROP COLUMN body", Some("items")),
        ("DROP TABLE items", None),
    ] {
        let (_fx, db) = open();
        run(
            &db,
            &["INSERT INTO items (id, body, note) VALUES ('a', 'b', 'n')"],
        )
        .unwrap();

        let result = run(
            &db,
            &[
                "UPDATE items SET body = 'c', note = 'm' WHERE id = 'a'",
                change,
            ],
        );

        assert!(result.is_ok(), "{change}: {result:?}");
        // Whatever the table still ships is signed: an unsigned column
        // fails the scan.
        if let Some(table) = table {
            let shipped = db.scan_table_for_local_changes(table, None, ScanFilters::default());
            assert!(shipped.is_ok_and(|c| !c.is_empty()), "{change}");
        }
    }
}

#[test]
fn a_common_table_expression_cannot_borrow_a_trigger_name_to_sign() {
    let (_fx, db) = open();
    let sign = "WITH z_dirty_a AS (\
                SELECT haex_sign_column('items', 'body', '1/aa', 'forged', 'id', 's') AS sig) \
                SELECT sig FROM z_dirty_a";
    let signature = |row: &rusqlite::Row<'_>| row.get::<_, Option<String>>(0);
    let mut outcomes = Vec::new();

    let result = db.read_guarded(&allow_all(), |conn| {
        Ok(conn.query_with_columns(sign, [], signature)?.rows)
    });
    outcomes.push(("guarded read", format!("{result:?}")));

    let result = db.read(|conn| Ok(conn.query_row(sign, [], signature)?));
    outcomes.push(("read", format!("{result:?}")));

    let result = db.write_guarded(&allow_all(), |tx| tx.query_map(sign, &[], signature));
    outcomes.push(("guarded write", format!("{result:?}")));

    for (path, outcome) in &outcomes {
        assert!(outcome.starts_with("Err("), "{path}: {outcome}");
    }
}
