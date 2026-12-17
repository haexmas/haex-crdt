//! `Database::read` / `Database::read_guarded` and pragmas: FTS5 asks
//! `PRAGMA data_version` on every read of its table, so the read-only rule
//! allows that pragma without an argument and keeps denying every other one.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::params;

use super::super::*;
use super::{source, Fixture};
use crate::db::error::DatabaseError;
use crate::error::Error;

const DOCS_FTS: &str = "CREATE VIRTUAL TABLE docs_fts_no_sync USING fts5(\
                        doc_id UNINDEXED, text, \
                        tokenize = 'unicode61 remove_diacritics 2');";

const MATCH_QUERY: &str = "SELECT doc_id FROM docs_fts_no_sync WHERE docs_fts_no_sync MATCH ?1";

fn open() -> (Fixture, Database) {
    let fx = Fixture::with_source(source(&[("0001_docs_fts", DOCS_FTS)]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO docs_fts_no_sync (doc_id, text) VALUES ('a', 'Crème brûlée recipe')",
            params![],
        )?;
        tx.execute(
            "INSERT INTO docs_fts_no_sync (doc_id, text) VALUES ('b', 'Bread dough')",
            params![],
        )?;
        Ok(())
    })
    .unwrap();
    (fx, db)
}

fn allow_all() -> SqlGuard {
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

fn database_error(err: Error) -> DatabaseError {
    match err {
        Error::Database(err) => err,
        other => panic!("expected a database error, got {other:?}"),
    }
}

/// Runs `sql` through `Database::read` and returns its error.
fn read_error(db: &Database, sql: &str) -> DatabaseError {
    database_error(
        db.read(|conn| {
            conn.query_with_columns(sql, [], |_| Ok(()))?;
            Ok(())
        })
        .unwrap_err(),
    )
}

#[test]
fn an_fts5_table_can_be_queried_with_match_through_read() {
    let (_fx, db) = open();
    let ids = db
        .read(|conn| Ok(conn.query_map(MATCH_QUERY, ["creme"], |row| row.get::<_, String>(0))?))
        .unwrap();
    assert_eq!(ids, ["a"]);
}

#[test]
fn read_guarded_queries_an_fts5_table_like_read() {
    let (_fx, db) = open();
    let rows = db
        .read_guarded(&allow_all(), |conn| {
            conn.query_with_columns(MATCH_QUERY, ["bread"], |row| row.get::<_, String>(0))
        })
        .unwrap();
    assert_eq!(rows.rows, ["b"]);
}

#[test]
fn read_allows_the_read_only_data_version_pragma_from_the_caller() {
    let (_fx, db) = open();
    let version = db
        .read(|conn| Ok(conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))?))
        .unwrap();
    assert!(version > 0);
    db.read(|conn| Ok(conn.query_row("pragma DATA_VERSION", [], |_| Ok(()))?))
        .unwrap();
}

#[test]
fn read_denies_data_version_with_an_argument() {
    let (_fx, db) = open();
    for sql in ["PRAGMA data_version = 1", "PRAGMA data_version(1)"] {
        assert!(
            matches!(read_error(&db, sql), DatabaseError::SqlGuardDenied { .. }),
            "{sql}"
        );
    }
}

#[test]
fn read_denies_every_other_pragma() {
    let (_fx, db) = open();
    for sql in [
        "PRAGMA journal_mode = DELETE",
        "PRAGMA user_version = 5",
        "PRAGMA user_version",
    ] {
        assert!(
            matches!(read_error(&db, sql), DatabaseError::SqlGuardDenied { .. }),
            "{sql}"
        );
    }
}
