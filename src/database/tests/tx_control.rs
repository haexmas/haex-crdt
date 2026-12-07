//! `Database::write` owns the transaction: a statement that commits, rolls
//! back or nests one would defeat the all-or-nothing guarantee, and a pragma
//! that changes the connection would outlive it.

use super::super::*;
use super::{source, Fixture};
use crate::db::error::DatabaseError;
use crate::error::Error;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

#[test]
fn transaction_control_statements_are_refused_and_nothing_persists() {
    for sql in [
        "COMMIT",
        "ROLLBACK",
        "BEGIN",
        "SAVEPOINT sp",
        "RELEASE SAVEPOINT sp",
    ] {
        let fx = Fixture::with_source(source(&[ITEMS]));
        let db = Database::open(fx.config.clone()).unwrap();
        let result = db.write(|tx| {
            tx.execute("INSERT INTO items (id, title) VALUES ('r1', 'a')", &[])?;
            tx.execute(sql, &[])?;
            Err::<(), _>(Error::Database(DatabaseError::ValidationError {
                reason: "caller aborts".into(),
            }))
        });
        assert!(result.is_err());
        let count: i64 = db
            .with_locked_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
                    .map_err(Error::from)
            })
            .unwrap();
        assert_eq!(count, 0, "`{sql}` must not let the insert survive");
    }
}

#[test]
fn a_refused_transaction_statement_names_itself() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    let err = db.write(|tx| tx.execute("COMMIT", &[])).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Database(DatabaseError::UnsupportedStatement { .. })
        ),
        "got {err:?}"
    );
}

#[test]
fn a_pragma_that_changes_the_connection_is_refused_but_foreign_key_ones_are_not() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    for sql in [
        "PRAGMA recursive_triggers = 1",
        "PRAGMA writable_schema(1)",
        "PRAGMA main.query_only = 1",
    ] {
        let err = db.write(|tx| tx.execute(sql, &[])).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Database(DatabaseError::UnsupportedStatement { .. })
            ),
            "`{sql}`: got {err:?}"
        );
    }
    db.write(|tx| {
        tx.execute("PRAGMA foreign_keys = 0", &[])?;
        tx.execute("PRAGMA defer_foreign_keys = 1", &[])
    })
    .unwrap();
}
