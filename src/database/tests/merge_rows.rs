//! Two rows found to be one (spec 011, US2): rows that collide on a merge
//! index (`_merge`) merge into the row with the smaller canonical key, cell
//! by cell, and every reference follows. A late change of the merged row
//! lands on the survivor. A merge records no conflict.
//!
//! References through join-table keys, chains and two-column foreign keys
//! are in `merge_references`.

use std::collections::HashSet;

use super::super::*;
use super::unique_conflict::{apply, nothing_held, write};
use super::{source, Fixture};
use crate::crdt::columns::{CONFLICTS_TABLE, DELETED_ROWS_TABLE, MERGED_ROWS_TABLE};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

pub(super) const CONTACTS: (&str, &str) = (
    "0001_contacts",
    "CREATE TABLE contacts (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL, \
     name TEXT, phone TEXT);
--> statement-breakpoint
     CREATE UNIQUE INDEX contacts_email_merge ON contacts (email);
--> statement-breakpoint
     CREATE UNIQUE INDEX contacts_phone_merge ON contacts (phone);",
);
pub(super) const NOTES: (&str, &str) = (
    "0002_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, \
     contact_id TEXT REFERENCES contacts(id), body TEXT);",
);

pub(super) fn open(schema: &[(&str, &str)]) -> Database {
    Database::open(Fixture::with_source(source(schema)).config).unwrap()
}

/// The changes `db` wrote or queued itself, in every table it has.
pub(super) fn own_changes(db: &Database) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    let tables: Vec<String> = db
        .read(|ro| {
            ro.query_map(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE '%_no_sync' AND name NOT LIKE 'sqlite_%' \
                 AND name NOT LIKE 'haex_crdt_%' AND name NOT LIKE 'haex_app_%'",
                [],
                |r| r.get(0),
            )
            .map_err(Error::from)
        })
        .unwrap();
    tables
        .iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, None, filters)
                .unwrap()
        })
        .collect()
}

/// Rounds of every store applying every other store's own changes; returns
/// the rows each store merged away.
pub(super) fn exchange(stores: &[&Database]) -> Vec<usize> {
    let mut merged = vec![0; stores.len()];
    for _ in 0..4 {
        for (from, source) in stores.iter().enumerate() {
            let changes = own_changes(source);
            for (to, target) in stores.iter().enumerate() {
                if from != to {
                    merged[to] += apply(target, changes.clone()).report.merged;
                }
            }
        }
    }
    merged
}

pub(super) fn query<T: rusqlite::types::FromSql>(db: &Database, sql: &str) -> Vec<Vec<T>> {
    db.read(|ro| {
        let columns = ro.query_with_columns(sql, [], |_| Ok(()))?.columns.len();
        ro.query_map(sql, [], |r| (0..columns).map(|i| r.get(i)).collect())
            .map_err(Error::from)
    })
    .unwrap()
}

/// `(id, email, name)` of every contact.
fn contacts(db: &Database) -> Vec<Vec<Option<String>>> {
    query(db, "SELECT id, email, name FROM contacts ORDER BY id")
}

/// `(id, contact_id)` of every note.
fn notes(db: &Database) -> Vec<Vec<Option<String>>> {
    query(db, "SELECT id, contact_id FROM notes ORDER BY id")
}

fn row(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some(v.to_string())).collect()
}

pub(super) fn count(db: &Database, table: &str) -> i64 {
    query::<i64>(db, &format!("SELECT COUNT(*) FROM {table}"))[0][0]
}

/// Two stores, each with a contact for `x@example.org` and a note referring
/// to it: `a` on the first, then `b` on the second, whose name is newer.
fn two_contacts() -> (Database, Database) {
    let (first, second) = (open(&[CONTACTS, NOTES]), open(&[CONTACTS, NOTES]));
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    write(
        &first,
        "INSERT INTO notes (id, contact_id, body) VALUES ('na', 'a', 'from a')",
    );
    write(
        &second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'x@example.org', 'Bob')",
    );
    write(
        &second,
        "INSERT INTO notes (id, contact_id, body) VALUES ('nb', 'b', 'from b')",
    );
    (first, second)
}

#[test]
fn contacts_with_one_email_merge_into_the_smaller_key_with_the_newer_cells() {
    let (first, second) = two_contacts();

    let merged = exchange(&[&first, &second]);

    for store in [&first, &second] {
        assert_eq!(contacts(store), [row(&["a", "x@example.org", "Bob"])]);
        assert_eq!(notes(store), [row(&["na", "a"]), row(&["nb", "a"])]);
        assert_eq!(
            count(store, CONFLICTS_TABLE),
            0,
            "a merge records no conflict"
        );
        assert_eq!(count(store, MERGED_ROWS_TABLE), 1);
        assert_eq!(
            query::<String>(store, "SELECT survivor_pks FROM haex_merged_rows"),
            [[r#"{"id":"a"}"#.to_string()]]
        );
    }
    assert_eq!(
        merged,
        [0, 1],
        "the second store meets the collision; the first receives its merge"
    );
    nothing_held(&[&first, &second]);
}

#[test]
fn a_merge_record_shipped_with_its_survivor_applies_where_the_merged_row_is() {
    let (first, second) = two_contacts();
    // The first store merges `b` into `a`: `b`'s newer name moves into `a`
    // and ships with the merge record, `a` not yet on the second store.
    apply(&first, own_changes(&second));

    apply(&second, own_changes(&first));

    assert_eq!(contacts(&second), [row(&["a", "x@example.org", "Bob"])]);
    assert_eq!(notes(&second), [row(&["na", "a"]), row(&["nb", "a"])]);
    nothing_held(&[&first, &second]);
}

#[test]
fn the_merged_row_leaves_no_tombstone() {
    let (first, second) = two_contacts();
    exchange(&[&first, &second]);
    for store in [&first, &second] {
        assert_eq!(count(store, DELETED_ROWS_TABLE), 0);
    }
}

#[test]
fn a_late_edit_of_the_merged_row_lands_on_the_survivor() {
    let (first, second) = two_contacts();
    let third = open(&[CONTACTS, NOTES]);
    apply(&third, own_changes(&second));
    exchange(&[&first, &second]);
    // The third store knows `b` but not the merge.
    write(&third, "UPDATE contacts SET name = 'Cy' WHERE id = 'b'");
    write(
        &third,
        "UPDATE notes SET contact_id = 'b', body = 'late' WHERE id = 'nb'",
    );

    apply(&first, own_changes(&third));

    assert_eq!(contacts(&first), [row(&["a", "x@example.org", "Cy"])]);
    assert_eq!(notes(&first), [row(&["na", "a"]), row(&["nb", "a"])]);

    exchange(&[&first, &second, &third]);
    for store in [&first, &second, &third] {
        assert_eq!(contacts(store), [row(&["a", "x@example.org", "Cy"])]);
        assert_eq!(notes(store), [row(&["na", "a"]), row(&["nb", "a"])]);
    }
    nothing_held(&[&first, &second, &third]);
}

#[test]
fn two_merge_indexes_colliding_at_once_merge_once() {
    let (first, second) = (open(&[CONTACTS]), open(&[CONTACTS]));
    write(
        &first,
        "INSERT INTO contacts (id, email, phone) VALUES ('a', 'x@example.org', '1')",
    );
    write(
        &second,
        "INSERT INTO contacts (id, email, phone) VALUES ('b', 'x@example.org', '1')",
    );

    let merged = exchange(&[&first, &second]);

    assert_eq!(merged, [0, 1]);
    for store in [&first, &second] {
        assert_eq!(contacts(store).len(), 1);
        assert_eq!(count(store, MERGED_ROWS_TABLE), 1);
    }
    nothing_held(&[&first, &second]);
}

#[test]
fn a_survivor_deleted_by_a_newer_delete_stays_deleted_and_the_merged_row_stays_gone() {
    let (first, second) = (open(&[CONTACTS]), open(&[CONTACTS]));
    let (third, fourth) = (open(&[CONTACTS]), open(&[CONTACTS]));
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    apply(&third, own_changes(&first));
    write(
        &second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'x@example.org', 'Bob')",
    );
    apply(&fourth, own_changes(&second));
    exchange(&[&first, &second]);
    write(&third, "DELETE FROM contacts WHERE id = 'a'");
    // The fourth store holds the merged row and only the delete of the
    // survivor when the merge record reaches it.
    apply(&fourth, own_changes(&third));

    exchange(&[&first, &second, &third]);
    // Not sent the delete again: only the shadow keeps the survivor away.
    for source in [&first, &second] {
        apply(&fourth, own_changes(source));
    }

    for store in [&first, &second, &third, &fourth] {
        assert_eq!(contacts(store), Vec::<Vec<Option<String>>>::new());
    }
    nothing_held(&[&first, &second, &third, &fourth]);
}

#[test]
fn a_merge_record_before_its_survivor_is_held_until_the_survivor_arrives() {
    let (first, second, third) = (
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
    );
    write(
        &second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'x@example.org', 'Bob')",
    );
    write(
        &second,
        "INSERT INTO notes (id, contact_id, body) VALUES ('nb', 'b', 'from b')",
    );
    apply(&third, own_changes(&second));
    // Every cell of `a` is newer than `b`'s: the merge moves none of them,
    // so the merge record travels without the survivor.
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    let outcome = apply(&first, own_changes(&second));
    assert_eq!(outcome.report.merged, 1);
    let deliveries: HashSet<String> = own_changes(&first)
        .iter()
        .filter(|change| change.table_name == MERGED_ROWS_TABLE)
        .map(|change| change.delivery_hlc().to_string())
        .collect();
    let (merge, survivor): (Vec<_>, Vec<_>) = own_changes(&first)
        .into_iter()
        .partition(|change| deliveries.contains(change.delivery_hlc()));
    assert!(survivor
        .iter()
        .all(|change| change.table_name != MERGED_ROWS_TABLE));

    let outcome = apply(&third, merge);

    assert!(outcome.report.held > 0, "{outcome:?}");
    assert_eq!(
        contacts(&third),
        [row(&["b", "x@example.org", "Bob"])],
        "the merged row stays until its survivor arrives"
    );

    let outcome = apply(&third, survivor);

    assert!(outcome.report.released > 0, "{outcome:?}");
    assert_eq!(contacts(&third), [row(&["a", "x@example.org", "Ann"])]);
    assert_eq!(notes(&third), [row(&["nb", "a"])]);
    nothing_held(&[&third]);
}
