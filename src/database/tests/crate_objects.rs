//! A caller cannot switch off stamping through the crate's own objects: a
//! guarded write may not write the delete log, the conflict table or the
//! bookkeeping tables, even when the consumer's authorizer allows
//! everything, and no write may create or drop a CRDT trigger. The triggers
//! a statement fires still write the delete log.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{CONFLICTS_TABLE, DELETED_ROWS_TABLE};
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
