//! How the engine treats the statements of a consumer migration: it keeps
//! the crate's transaction open, and a CREATE TABLE the CRDT transform
//! refuses fails the migration even behind a leading comment.

use super::*;
use crate::db::error::DatabaseError;

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare(&format!("PRAGMA table_info('{table}')"))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn a_migration_cannot_end_the_transaction_it_runs_in() {
    for ending in [
        "COMMIT;",
        "END TRANSACTION;",
        "ROLLBACK;",
        "BEGIN;",
        "-- done\ncommit;",
    ] {
        let mut conn = Connection::open_in_memory().unwrap();
        let sql = format!(
            "CREATE TABLE early_no_sync (id INTEGER PRIMARY KEY);\n\
             --> statement-breakpoint\n{ending}"
        );
        let src = source_from(&[("0001_ends", &sql)]);

        let err = run_migrations(&mut conn, &src).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Database(DatabaseError::UnsupportedStatement { .. })
            ),
            "{ending}: got {err:?}"
        );
        assert!(!table_exists(&conn, "early_no_sync"), "{ending}");
        assert!(journal_names(&conn, TABLE_APP_MIGRATIONS).is_empty());
    }
}

#[test]
fn a_savepoint_inside_a_migration_is_allowed() {
    let mut conn = Connection::open_in_memory().unwrap();
    let src = source_from(&[(
        "0001_savepoint",
        "SAVEPOINT trial;\n--> statement-breakpoint\n\
         CREATE TABLE trial_no_sync (id INTEGER PRIMARY KEY);\n--> statement-breakpoint\n\
         ROLLBACK TO trial;\n--> statement-breakpoint\n\
         RELEASE trial;",
    )]);

    run_migrations(&mut conn, &src).unwrap();
    assert!(!table_exists(&conn, "trial_no_sync"));
    assert_eq!(
        journal_names(&conn, TABLE_APP_MIGRATIONS),
        ["0001_savepoint"]
    );
}

#[test]
fn a_refused_create_table_behind_a_comment_fails_the_migration() {
    let mut conn = Connection::open_in_memory().unwrap();
    let src = source_from(&[(
        "0001_users",
        "-- users keyed by email\n\
         CREATE TABLE users (id TEXT PRIMARY KEY, email TEXT UNIQUE ON CONFLICT REPLACE);",
    )]);

    let err = run_migrations(&mut conn, &src).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Database(DatabaseError::UnsupportedStatement { .. })
        ),
        "got {err:?}"
    );
    assert!(!table_exists(&conn, "users"));
}

#[test]
fn conflict_keywords_inside_a_literal_do_not_refuse_a_table() {
    let mut conn = Connection::open_in_memory().unwrap();
    let src = source_from(&[(
        "0001_notes",
        "-- a note may read ON CONFLICT REPLACE\n\
         CREATE TABLE notes (id TEXT PRIMARY KEY, v TEXT DEFAULT 'ON CONFLICT REPLACE');",
    )]);

    run_migrations(&mut conn, &src).unwrap();
    assert!(columns(&conn, "notes")
        .iter()
        .any(|c| c == HLC_TIMESTAMP_COLUMN));
}
