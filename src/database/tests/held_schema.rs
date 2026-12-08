//! Groups for a table or column this store does not have yet are held and
//! applied once a migration creates it (spec 002, US1-3, FR-009).

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};

use super::super::*;
use super::held_support::{assert_accounted, flat, store, GrowingSource};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::HeldReason;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTE: (&str, &str) = ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;");
const TAGS: (&str, &str) = (
    "0003_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, label TEXT);",
);

#[test]
fn a_group_for_a_missing_column_is_held_and_applied_by_the_migration() {
    let b = store(GrowingSource::with(&[ITEMS, NOTE]));
    b.write("INSERT INTO items (id, title, note) VALUES ('a', 't', 'n')");
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source.clone());

    let groups = b.groups(&["items"]);
    let outcome = a.db.apply_remote_changes(flat(&groups)).unwrap();

    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::MissingColumn {
            table: "items".into(),
            column: "note".into()
        }
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 0, "held whole");
    assert_accounted(&outcome, flat(&groups).len(), 0);

    source.add(NOTE.0, NOTE.1);
    let report = a.db.apply_migrations().unwrap();

    let retry = report.retry.expect("the migration retried").unwrap();
    assert_eq!(retry.released.len(), 1);
    assert_eq!(a.db.last_retry(), Some(Ok(retry)));
    assert_eq!(
        a.text("SELECT title || '/' || note FROM items WHERE id = 'a'"),
        Some("t/n".into())
    );
    assert!(a.held().is_empty());
}

#[test]
fn a_group_for_a_missing_table_is_held_and_applied_when_it_is_created() {
    let b = store(GrowingSource::with(&[ITEMS, TAGS]));
    b.write("INSERT INTO tags (id, label) VALUES ('t', 'red')");
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source.clone());

    let outcome =
        a.db.apply_remote_changes(flat(&b.groups(&["tags"])))
            .unwrap();

    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::MissingTable("tags".into())
    );

    source.add(TAGS.0, TAGS.1);
    a.db.apply_migrations().unwrap();

    assert_eq!(
        a.text("SELECT label FROM tags WHERE id = 't'"),
        Some("red".into())
    );
}

#[test]
fn a_delete_for_a_missing_table_is_held_and_shadows_a_late_insert() {
    let b = store(GrowingSource::with(&[ITEMS, TAGS]));
    b.write("INSERT INTO tags (id, label) VALUES ('t', 'red')");
    let late_insert = flat(&b.groups(&["tags"]));
    b.write("DELETE FROM tags WHERE id = 't'");
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source.clone());

    let outcome =
        a.db.apply_remote_changes(flat(&b.groups(&[DELETED_ROWS_TABLE])))
            .unwrap();
    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::MissingTable("tags".into())
    );

    source.add(
        TAGS.0,
        "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, label TEXT);",
    );
    let report = a.db.apply_migrations().unwrap();
    let retry = report.retry.expect("a group was held").unwrap();
    assert_eq!(retry.released.len(), 1);
    assert!(a.held().is_empty());

    // The delete is on record now: the row it deleted, arriving late from
    // another peer, stays deleted. (A row a migration seeds is stamped after
    // the remote delete and wins, as it would without holding.)
    let late = a.db.apply_remote_changes(late_insert).unwrap();
    assert_eq!(late.report.applied, 0);
    assert!(late.report.skipped_shadowed_by_delete > 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM tags WHERE id = 't'"), 0);
}

#[test]
fn a_schema_mode_write_that_adds_the_column_releases_the_group() {
    let b = store(GrowingSource::with(&[ITEMS, NOTE]));
    b.write("INSERT INTO items (id, title, note) VALUES ('a', 't', 'n')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    assert_eq!(a.held().len(), 1);

    let guard = SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    };
    let options = GuardedWriteOptions {
        schema_mode: true,
        local: false,
    };
    a.db.write_guarded_with(&guard, options, |tx| {
        tx.execute("ALTER TABLE items ADD COLUMN note TEXT", &[])?;
        Ok(())
    })
    .unwrap();

    assert!(a.held().is_empty());
    assert_eq!(a.db.last_retry().unwrap().unwrap().released.len(), 1);
    assert_eq!(
        a.text("SELECT note FROM items WHERE id = 'a'"),
        Some("n".into())
    );
}
