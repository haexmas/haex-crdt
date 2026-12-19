//! A table keyed by the two references it joins syncs like any other: two
//! stores writing the same key end with one row, merged cell by cell, and a
//! delete against a newer re-insert converges to the re-inserted row.

use super::super::*;
use super::resend_support::verifies;
use super::{source, Fixture};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const NOTES: (&str, &str) = (
    "0001_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const TAGS: (&str, &str) = (
    "0002_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT);",
);
const NOTE_TAGS: (&str, &str) = (
    "0003_note_tags",
    "CREATE TABLE note_tags (note_id TEXT NOT NULL REFERENCES notes(id), \
     tag_id TEXT NOT NULL REFERENCES tags(id), label TEXT, PRIMARY KEY (note_id, tag_id));",
);

const SYNCED: [&str; 4] = ["notes", "tags", "note_tags", DELETED_ROWS_TABLE];

fn open() -> Database {
    Database::open(Fixture::with_source(source(&[NOTES, TAGS, NOTE_TAGS])).config).unwrap()
}

/// Every change of every synced table this store wrote itself.
fn own_changes(db: &Database) -> Vec<ColumnChange> {
    SYNCED
        .iter()
        .flat_map(|table| {
            let filters = ScanFilters {
                origin_node: Some(db.device_id()),
                ..ScanFilters::default()
            };
            db.scan_table_for_local_changes(table, None, filters)
                .unwrap()
        })
        .collect()
}

/// Runs `statements` in one transaction.
fn write(db: &Database, statements: &[&str]) {
    db.write(|tx| {
        for sql in statements {
            tx.execute(sql, &[])?;
        }
        Ok(())
    })
    .unwrap();
}

fn exchange(a: &Database, b: &Database) {
    for _ in 0..3 {
        let (from_a, from_b) = (own_changes(a), own_changes(b));
        a.apply_remote_changes(from_b).unwrap();
        b.apply_remote_changes(from_a).unwrap();
    }
}

fn join_rows(db: &Database) -> Vec<(String, String, Option<String>)> {
    db.read(|ro| {
        ro.query_map(
            "SELECT note_id, tag_id, label FROM note_tags ORDER BY note_id, tag_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

/// Two stores sharing note `n` and tag `t`.
fn shared() -> (Database, Database) {
    let (a, b) = (open(), open());
    write(
        &a,
        &[
            "INSERT INTO notes (id, title) VALUES ('n', 'note')",
            "INSERT INTO tags (id, name) VALUES ('t', 'tag')",
        ],
    );
    b.apply_remote_changes(own_changes(&a)).unwrap();
    (a, b)
}

fn assert_everything_verifies(stores: &[&Database]) {
    for store in stores {
        let changes = own_changes(store);
        assert!(!changes.is_empty());
        for change in &changes {
            assert!(verifies(change), "{change:?}");
        }
        assert!(store.held_groups().unwrap().is_empty());
    }
}

fn row(label: &str) -> Vec<(String, String, Option<String>)> {
    vec![("n".into(), "t".into(), Some(label.into()))]
}

#[test]
fn two_stores_writing_one_composite_key_hold_one_row_with_the_newer_value() {
    let (a, b) = shared();
    write(
        &a,
        &["INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 't', 'older')"],
    );
    write(
        &b,
        &["INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 't', 'newer')"],
    );

    exchange(&a, &b);

    assert_eq!(join_rows(&a), row("newer"));
    assert_eq!(join_rows(&b), row("newer"));
    assert_everything_verifies(&[&a, &b]);
}

#[test]
fn a_delete_against_a_newer_re_insert_converges_to_the_re_inserted_row() {
    let (a, b) = shared();
    write(
        &a,
        &["INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 't', 'first')"],
    );
    exchange(&a, &b);
    assert_eq!(join_rows(&b), row("first"));

    write(
        &a,
        &["DELETE FROM note_tags WHERE note_id = 'n' AND tag_id = 't'"],
    );
    write(
        &b,
        &[
            "DELETE FROM note_tags WHERE note_id = 'n' AND tag_id = 't'",
            "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 't', 'again')",
        ],
    );

    exchange(&a, &b);

    assert_eq!(join_rows(&a), row("again"));
    assert_eq!(join_rows(&b), row("again"));
    assert_everything_verifies(&[&a, &b]);
}
