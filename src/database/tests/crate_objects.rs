//! A caller cannot switch off stamping through the crate's own objects: a
//! guarded write may not write the delete log, the conflict table, the
//! merge records or the bookkeeping tables, even when the consumer's
//! authorizer allows everything, and no write may create or drop a CRDT
//! trigger. The triggers a statement fires still write the delete log.
//! Guarded SQL may not read the conflict table or the merge records.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{CONFLICTS_TABLE, DELETED_ROWS_TABLE, MERGED_ROWS_TABLE};
use crate::db::error::DatabaseError;
use crate::error::Error;
use crate::table_names::TABLE_CRDT_CONFIGS;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);

fn allow_all() -> SqlGuard {
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

fn delete_log_rows(db: &Database) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM {DELETED_ROWS_TABLE}"),
            [],
            |r| r.get(0),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn a_guarded_write_may_not_touch_the_bookkeeping_tables() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    for sql in [
        format!("UPDATE {TABLE_CRDT_CONFIGS} SET value = '0' WHERE key = 'triggers_enabled'"),
        format!("DELETE FROM {DELETED_ROWS_TABLE}"),
        format!("UPDATE {CONFLICTS_TABLE} SET resolved = 'x'"),
        format!("UPDATE {MERGED_ROWS_TABLE} SET survivor_pks = 'x'"),
        format!("DROP TABLE {TABLE_CRDT_CONFIGS}"),
    ] {
        let err = db
            .write_guarded(&allow_all(), |tx| tx.execute(&sql, &[]))
            .unwrap_err();
        assert!(
            matches!(err, Error::Database(DatabaseError::SqlGuardDenied { .. })),
            "`{sql}`: got {err:?}"
        );
    }
}

#[test]
fn the_triggers_a_guarded_delete_fires_still_write_the_delete_log() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, body) VALUES ('r1', 'a')", &[]))
        .unwrap();
    db.write_guarded(&allow_all(), |tx| {
        tx.execute("DELETE FROM items WHERE id = 'r1'", &[])
    })
    .unwrap();
    assert_eq!(delete_log_rows(&db), 1);
}

#[test]
fn no_write_may_create_or_drop_a_crdt_trigger() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    for sql in [
        "DROP TRIGGER z_dirty_items_delete",
        "CREATE TRIGGER Z_DIRTY_items_shadow AFTER INSERT ON items BEGIN SELECT 1; END",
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
}

#[test]
fn guarded_sql_cannot_read_the_conflicts() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    let sql = format!("SELECT COUNT(*) FROM {CONFLICTS_TABLE}");
    let cte_sql = format!(
        "WITH z_dirty_leak AS (SELECT loser_pks FROM {CONFLICTS_TABLE}) \
         SELECT COUNT(*) FROM z_dirty_leak"
    );

    let read = db
        .read_guarded(&allow_all(), |connection| {
            connection.query_with_columns(&cte_sql, [], |row| row.get::<_, i64>(0))
        })
        .unwrap_err();
    let write = db
        .write_guarded(&allow_all(), |tx| {
            tx.execute(
                &format!(
                    "UPDATE items SET body = (WITH z_dirty_leak AS \
                     (SELECT loser_pks FROM {CONFLICTS_TABLE}) \
                     SELECT loser_pks FROM z_dirty_leak)"
                ),
                &[],
            )
        })
        .unwrap_err();

    for err in [read, write] {
        assert!(
            matches!(err, Error::Database(DatabaseError::SqlGuardDenied { .. })),
            "got {err:?}"
        );
    }
    let count = db
        .read(|connection| Ok(connection.query_row(&sql, [], |row| row.get::<_, i64>(0))?))
        .expect("an unguarded read still sees the table");
    assert_eq!(count, 0);
}

#[test]
fn guarded_sql_cannot_read_the_merged_rows() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    let read = db
        .read_guarded(&allow_all(), |connection| {
            connection.query_with_columns(
                &format!(
                    "WITH z_dirty_leak AS (SELECT merged_pks FROM {MERGED_ROWS_TABLE}) \
                     SELECT COUNT(*) FROM z_dirty_leak"
                ),
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap_err();
    let write = db
        .write_guarded(&allow_all(), |tx| {
            tx.execute(
                &format!("UPDATE items SET body = (SELECT survivor_pks FROM {MERGED_ROWS_TABLE})"),
                &[],
            )
        })
        .unwrap_err();

    for err in [read, write] {
        assert!(
            matches!(err, Error::Database(DatabaseError::SqlGuardDenied { .. })),
            "got {err:?}"
        );
    }
}
