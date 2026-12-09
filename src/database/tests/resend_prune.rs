//! Resend entries go with the delete log's retention and with their row
//! (spec 003, R9; T038).

use super::held_support::{flat, store, GrowingSource, Store};
use crate::crdt::cleanup::RetentionPolicy;
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::resend;
use crate::error::Error;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

fn queue(store: &Store, id: &str, delivered_at: &str) {
    let row_key = format!(r#"{{"id":"{id}"}}"#);
    store
        .db
        .with_locked_conn(|conn| {
            resend::queue_kept_against(conn, "items", &row_key, "title", delivered_at, None)
                .map_err(Error::from)
        })
        .unwrap();
}

fn queued(store: &Store) -> Vec<String> {
    store
        .db
        .with_locked_conn(|conn| {
            Ok(resend::due(conn, "items", None)?
                .into_iter()
                .map(|entry| entry.row_key)
                .collect())
        })
        .unwrap()
}

fn fresh(store: &Store) -> String {
    store.db.hlc().new_timestamp().unwrap().to_string()
}

#[test]
fn cleanup_prunes_entries_by_the_delete_log_cutoff() {
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write("INSERT INTO items (id, title) VALUES ('old', 'x'), ('new', 'y')");
    queue(&a, "old", "1/1");
    queue(&a, "new", &fresh(&a));

    a.db.cleanup_deleted_rows(RetentionPolicy::TimeBasedDays { days: 1 }, |_, _| Ok(()))
        .unwrap();
    assert_eq!(queued(&a), vec![r#"{"id":"new"}"#.to_string()]);

    a.db.cleanup_deleted_rows(RetentionPolicy::All, |_, _| Ok(()))
        .unwrap();
    assert!(queued(&a).is_empty());
}

#[test]
fn a_local_delete_drops_the_rows_entries() {
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write("INSERT INTO items (id, title) VALUES ('gone', 'x'), ('kept', 'y')");
    let delivered_at = fresh(&a);
    queue(&a, "gone", &delivered_at);
    queue(&a, "kept", &delivered_at);

    a.write("DELETE FROM items WHERE id = 'gone'");

    assert_eq!(queued(&a), vec![r#"{"id":"kept"}"#.to_string()]);
}

#[test]
fn a_remote_delete_drops_the_rows_entries() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('gone', 'x'), ('kept', 'y')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    let delivered_at = fresh(&a);
    queue(&a, "gone", &delivered_at);
    queue(&a, "kept", &delivered_at);

    b.write("DELETE FROM items WHERE id = 'gone'");
    a.db.apply_remote_changes(flat(&b.groups(&[DELETED_ROWS_TABLE])))
        .unwrap();

    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'gone'"), 0);
    assert_eq!(queued(&a), vec![r#"{"id":"kept"}"#.to_string()]);
}
