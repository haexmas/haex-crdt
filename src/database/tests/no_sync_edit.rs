//! An edit confined to a `_no_sync` column is device-local state: it must not
//! make the row look newer than a remote delete.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, cache_no_sync TEXT);",
);

fn item_count(db: &Database) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .map_err(crate::Error::from)
    })
    .unwrap()
}

fn sync(from: &Database, to: &Database, table: &str) {
    let changes = from
        .scan_table_for_local_changes(table, None, ScanFilters::default())
        .unwrap();
    to.apply_remote_changes(changes).unwrap();
}

fn advance_past_delete(delete_source: &Database, replica: &Database) {
    let delete_hlc = delete_source
        .with_locked_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {HLC_TIMESTAMP_COLUMN} FROM {DELETED_ROWS_TABLE} \
                     WHERE table_name = 'items' LIMIT 1"
                ),
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(crate::Error::from)
        })
        .unwrap();
    replica.inner.hlc.advance_past_remote(&delete_hlc).unwrap();
}

fn replicas() -> (Fixture, Database, Fixture, Database) {
    let fa = Fixture::with_source(source(&[ITEMS]));
    let fb = Fixture::with_source(source(&[ITEMS]));
    let a = Database::open(fa.config.clone()).unwrap();
    let b = Database::open(fb.config.clone()).unwrap();
    (fa, a, fb, b)
}

#[test]
fn local_only_edit_does_not_shield_a_row_from_a_remote_delete() {
    let (_fa, a, _fb, b) = replicas();
    a.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 'a')", &[]))
        .unwrap();
    sync(&a, &b, "items");

    a.write(|tx| tx.execute("DELETE FROM items WHERE id = 'r1'", &[]))
        .unwrap();
    advance_past_delete(&a, &b);
    b.write(|tx| tx.execute("UPDATE items SET cache_no_sync = 'x' WHERE id = 'r1'", &[]))
        .unwrap();

    sync(&a, &b, DELETED_ROWS_TABLE);

    assert_eq!(item_count(&b), 0, "the remote delete must reach the row");
}

#[test]
fn edit_of_a_synced_column_after_the_delete_still_keeps_the_row() {
    let (_fa, a, _fb, b) = replicas();
    a.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 'a')", &[]))
        .unwrap();
    sync(&a, &b, "items");

    a.write(|tx| tx.execute("DELETE FROM items WHERE id = 'r1'", &[]))
        .unwrap();
    advance_past_delete(&a, &b);
    b.write(|tx| tx.execute("UPDATE items SET title = 'newer' WHERE id = 'r1'", &[]))
        .unwrap();

    sync(&a, &b, DELETED_ROWS_TABLE);

    assert_eq!(
        item_count(&b),
        1,
        "a newer synced edit wins over the delete"
    );
}

#[test]
fn a_local_only_upsert_does_not_shield_a_key_only_row_from_a_remote_delete() {
    const KEYS: (&str, &str) = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, cache_no_sync TEXT);",
    );
    let fa = Fixture::with_source(source(&[KEYS]));
    let fb = Fixture::with_source(source(&[KEYS]));
    let a = Database::open(fa.config.clone()).unwrap();
    let b = Database::open(fb.config.clone()).unwrap();
    // A key-only row ships nothing, so each store creates it itself.
    for store in [&a, &b] {
        store
            .write(|tx| tx.execute("INSERT INTO items (id) VALUES ('r1')", &[]))
            .unwrap();
    }
    a.write(|tx| tx.execute("DELETE FROM items WHERE id = 'r1'", &[]))
        .unwrap();
    advance_past_delete(&a, &b);
    b.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, cache_no_sync) VALUES ('r1', 'x') \
             ON CONFLICT(id) DO UPDATE SET cache_no_sync = excluded.cache_no_sync",
            &[],
        )
    })
    .unwrap();

    sync(&a, &b, DELETED_ROWS_TABLE);

    assert_eq!(item_count(&b), 0, "the remote delete must reach the row");
}

#[test]
fn an_update_spelling_a_shipped_column_with_a_no_sync_suffix_is_restamped() {
    // Stored `draft_NO_SYNC` does not end in `_no_sync`, so it ships.
    const DRAFTS: (&str, &str) = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, draft_NO_SYNC TEXT);",
    );
    let fx = Fixture::with_source(source(&[DRAFTS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, draft_NO_SYNC) VALUES ('r1', 'a')",
            &[],
        )
    })
    .unwrap();
    let before = super::renamed_columns::hlcs(&db, "items", "r1");

    db.write(|tx| tx.execute("UPDATE items SET draft_no_sync = 'b' WHERE id = 'r1'", &[]))
        .unwrap();

    let after = super::renamed_columns::hlcs(&db, "items", "r1");
    assert_ne!(
        after["draft_NO_SYNC"], before["draft_NO_SYNC"],
        "a new value needs a new HLC"
    );
}
