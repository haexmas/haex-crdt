//! Held groups survive a reopen, are discarded only when their rows are
//! deleted, and are never held or applied twice (spec 002, US1-5, US1-6,
//! US1-7, US2-5).

use super::super::*;
use super::held_support::{assert_accounted, flat, store, GrowingSource};
use crate::crdt::apply::SkipReason;
use crate::crdt::columns::DELETED_ROWS_TABLE;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, \
     email TEXT UNIQUE, body TEXT);",
);

/// B inserts `a` and then changes only its title, so the first group lacks
/// the title.
fn split_row() -> Vec<Vec<crate::ColumnChange>> {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, body) VALUES ('a', 'first', 'text')");
    b.write("UPDATE items SET title = 'second' WHERE id = 'a'");
    b.groups(&["items"])
}

#[test]
fn a_held_group_survives_a_reopen() {
    let groups = split_row();
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(groups[0].clone()).unwrap();
    let config = a.fx.config.clone();
    drop(a.db);

    let reopened = Database::open(config).unwrap();

    assert_eq!(reopened.held_groups().unwrap().len(), 1);
    let outcome = reopened.apply_remote_changes(groups[1].clone()).unwrap();
    assert_eq!(outcome.groups.released.len(), 1);
}

#[test]
fn a_held_update_of_a_row_deleted_locally_is_discarded() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, email) VALUES ('x', 't', 'old')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    a.write("INSERT INTO items (id, title, email) VALUES ('local', 't', 'taken')");
    b.write("UPDATE items SET email = 'taken' WHERE id = 'x'");
    let update = b.groups(&["items"]).pop().unwrap();
    let held = a.db.apply_remote_changes(update.clone()).unwrap();
    assert_eq!(held.groups.held.len(), 1);

    a.write("DELETE FROM items WHERE id = 'x'");
    let retry = a.db.retry_held().unwrap();

    assert_eq!(retry.discarded.len(), 1);
    assert!(retry.released.is_empty());
    assert!(a.held().is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'x'"), 0);
}

#[test]
fn a_held_group_of_a_row_a_newer_remote_delete_removes_is_discarded() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, body) VALUES ('a', 'first', 'text')");
    b.write("UPDATE items SET title = 'second' WHERE id = 'a'");
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(groups[0].clone()).unwrap();
    b.write("DELETE FROM items WHERE id = 'a'");
    let delete = flat(&b.groups(&[DELETED_ROWS_TABLE]));

    let outcome = a.db.apply_remote_changes(delete.clone()).unwrap();

    assert_eq!(outcome.groups.discarded.len(), 1);
    assert!(a.held().is_empty());
    assert_accounted(&outcome, delete.len(), groups[0].len());
}

#[test]
fn an_insert_the_delete_log_shadows_is_skipped_not_held() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 't')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    // B edits the body before A deletes the row, so A's delete is newer.
    b.write("UPDATE items SET body = 'edit' WHERE id = 'a'");
    a.write("DELETE FROM items WHERE id = 'a'");
    let edit = b.groups(&["items"]).pop().unwrap();

    let outcome = a.db.apply_remote_changes(edit).unwrap();

    assert!(outcome.groups.held.is_empty());
    assert!(outcome
        .skipped
        .iter()
        .all(|s| s.reason == SkipReason::ShadowedByDelete));
    assert!(a.held().is_empty());
}

#[test]
fn a_held_group_arriving_again_is_held_once_and_not_applied() {
    let groups = split_row();
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(groups[0].clone()).unwrap();

    let again = a.db.apply_remote_changes(groups[0].clone()).unwrap();

    assert_eq!(again.groups.held.len(), 1);
    assert_eq!(a.held().len(), 1);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 0);
    assert_accounted(&again, groups[0].len(), 0);
}
