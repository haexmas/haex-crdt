//! A row deleted and inserted again in one transaction: both writes share
//! the transaction's HLC, so the row's tombstone must not reach a peer, or
//! the peer would let it shadow the live row and drop it.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

fn local_changes(db: &Database) -> Vec<ColumnChange> {
    [DELETED_ROWS_TABLE, "items"]
        .into_iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, None, ScanFilters::default())
                .unwrap()
        })
        .collect()
}

fn count(db: &Database, sql: &str) -> i64 {
    db.with_locked_conn(|conn| conn.query_row(sql, [], |r| r.get(0)).map_err(Error::from))
        .unwrap()
}

#[test]
fn a_row_deleted_and_inserted_again_in_one_write_reaches_a_peer() {
    let db = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[]))
        .unwrap();
    let peer = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    peer.apply_remote_changes(local_changes(&db)).unwrap();

    db.write(|tx| {
        tx.execute("DELETE FROM items WHERE id = 'a'", &[])?;
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 'y')", &[])
    })
    .unwrap();
    peer.apply_remote_changes(local_changes(&db)).unwrap();

    assert_eq!(
        count(
            &peer,
            "SELECT COUNT(*) FROM items WHERE id = 'a' AND title = 'y'"
        ),
        1,
        "the live row must not be shadowed by its own tombstone"
    );
}

#[test]
fn inserting_a_deleted_row_again_retires_its_tombstone() {
    let db = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[]))
        .unwrap();
    db.write(|tx| tx.execute("DELETE FROM items WHERE id = 'a'", &[]))
        .unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('b', 'x')", &[]))
        .unwrap();
    db.write(|tx| tx.execute("DELETE FROM items WHERE id = 'b'", &[]))
        .unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM haex_deleted_rows"), 2);

    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'y')", &[]))
        .unwrap();

    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM haex_deleted_rows \
             WHERE json_extract(row_pks, '$.id') = 'a'"
        ),
        0,
        "the live row supersedes its tombstone"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM haex_deleted_rows"),
        1,
        "another row's tombstone stays"
    );
}

#[test]
fn a_guarded_write_retires_the_tombstone_through_the_trigger() {
    let db = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    let guard = SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    };
    db.write_guarded(&guard, |tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[])?;
        tx.execute("DELETE FROM items WHERE id = 'a'", &[])?;
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 'y')", &[])?;
        Ok(())
    })
    .unwrap();

    assert_eq!(count(&db, "SELECT COUNT(*) FROM haex_deleted_rows"), 0);
}

#[test]
fn the_tombstone_lookup_uses_the_delete_log_index() {
    let db = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    let plan: Vec<String> = db
        .with_locked_conn(|conn| {
            conn.prepare(
                "EXPLAIN QUERY PLAN DELETE FROM haex_deleted_rows \
                 WHERE table_name = 'items' AND row_pks = '{\"id\":\"a\"}'",
            )?
            .query_map([], |r| r.get(3))?
            .collect::<rusqlite::Result<_>>()
            .map_err(Error::from)
        })
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("haex_deleted_rows_row_index")),
        "{plan:?}"
    );
}
