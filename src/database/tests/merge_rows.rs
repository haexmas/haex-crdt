//! Two rows found to be one (spec 011, US2): rows that collide on a merge
//! index (`_merge`) merge into the row with the smaller canonical key, cell
//! by cell, every reference follows, and the merged row is deleted through
//! the delete log, its entry naming the survivor. A store that still holds
//! the merged row merges it when that delete reaches it. A merge records no
//! conflict.
//!
//! References through join-table keys, chains and two-column foreign keys
//! are in `merge_references`, late changes to a merged row in `merge_late`.

use super::super::*;
use super::unique_conflict::{apply, nothing_held, write};
use super::{signed, source, Fixture};
use crate::crdt::columns::{CONFLICTS_TABLE, DELETED_ROWS_TABLE, MERGED_INTO_COLUMN};
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use serde_json::json;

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
pub(super) fn contacts(db: &Database) -> Vec<Vec<Option<String>>> {
    query(db, "SELECT id, email, name FROM contacts ORDER BY id")
}

/// `(id, contact_id)` of every note.
pub(super) fn notes(db: &Database) -> Vec<Vec<Option<String>>> {
    query(db, "SELECT id, contact_id FROM notes ORDER BY id")
}

pub(super) fn row(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some(v.to_string())).collect()
}

pub(super) fn count(db: &Database, table: &str) -> i64 {
    query::<i64>(db, &format!("SELECT COUNT(*) FROM {table}"))[0][0]
}

/// Two stores, each with a contact for `x@example.org` and a note referring
/// to it: `a` on the first, then `b` on the second, whose name is newer.
pub(super) fn two_contacts() -> (Database, Database) {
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

/// `(row_pks, merged_into)` of every merge's delete in the log.
pub(super) fn merge_deletes(db: &Database) -> Vec<Vec<String>> {
    query(
        db,
        &format!(
            "SELECT row_pks, {MERGED_INTO_COLUMN} FROM {DELETED_ROWS_TABLE} \
             WHERE {MERGED_INTO_COLUMN} IS NOT NULL ORDER BY row_pks"
        ),
    )
}

/// `changes` split into the group of the merge's delete and the rest.
pub(super) fn split_merge_group(
    changes: Vec<ColumnChange>,
) -> (Vec<ColumnChange>, Vec<ColumnChange>) {
    let delivery = changes
        .iter()
        .find(|c| c.table_name == DELETED_ROWS_TABLE && c.column_name == MERGED_INTO_COLUMN)
        .map(|c| c.delivery_hlc().to_string())
        .expect("a merge's delete");
    changes
        .into_iter()
        .partition(|c| c.delivery_hlc() == delivery)
}

fn remote_cell(
    table: &str,
    id: &str,
    column: &str,
    hlc: &str,
    value: serde_json::Value,
) -> ColumnChange {
    signed(ColumnChange {
        table_name: table.into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: column.into(),
        hlc_timestamp: hlc.into(),
        value,
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })
}

fn advance_hlc(hlc: &str, millis: u64) -> String {
    let (physical, node) = hlc.split_once('/').unwrap();
    format!("{}/{node}", physical.parse::<u64>().unwrap() + millis)
}

#[test]
fn equal_hlc_cells_choose_the_same_value_when_stores_merge_in_different_states() {
    let first = open(&[CONTACTS]);
    let second = open(&[CONTACTS]);
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'a@example.org', 'Ann'), \
         ('b', 'b@example.org', 'Zed')",
    );
    write(
        &second,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'a@example.org', 'Zed'), \
         ('b', 'b@example.org', 'Ann')",
    );
    let latest = [&first, &second]
        .into_iter()
        .flat_map(own_changes)
        .map(|change| change.hlc_timestamp)
        .max_by(|a, b| crate::crdt::hlc::compare_hlc_strings(a, b))
        .unwrap();
    let tie = advance_hlc(&latest, 1_000);
    let collision = advance_hlc(&tie, 1_000);
    for (db, a_name, b_name) in [(&first, "Ann", "Zed"), (&second, "Zed", "Ann")] {
        let names = own_changes(db)
            .into_iter()
            .filter(|change| change.table_name == "contacts" && change.column_name == "name")
            .map(|mut change| {
                change.hlc_timestamp = tie.clone();
                signed(change)
            })
            .collect();
        apply(db, names);
        let outcome = apply(
            db,
            vec![
                remote_cell("contacts", "a", "name", &tie, json!(a_name)),
                remote_cell("contacts", "b", "name", &tie, json!(b_name)),
                remote_cell(
                    "contacts",
                    "a",
                    "email",
                    &collision,
                    json!("same@example.org"),
                ),
                remote_cell(
                    "contacts",
                    "b",
                    "email",
                    &collision,
                    json!("same@example.org"),
                ),
            ],
        );
        assert_eq!(outcome.report.merged, 1, "{outcome:?}");
    }

    assert_eq!(contacts(&first), [row(&["a", "same@example.org", "Zed"])]);
    assert_eq!(contacts(&second), contacts(&first));
    exchange(&[&first, &second]);
    assert_eq!(contacts(&second), contacts(&first));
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
        assert_eq!(
            merge_deletes(store),
            [[r#"{"id":"b"}"#, r#"{"id":"a"}"#]],
            "the merged row's delete names its survivor"
        );
    }
    assert_eq!(
        merged,
        [0, 1],
        "the second store meets the collision; the first only receives it"
    );
    nothing_held(&[&first, &second]);
}

#[test]
fn a_store_holding_the_merged_row_and_a_note_merges_on_the_delete_whatever_the_batch_boundaries() {
    for order in ["one batch", "survivor first", "merge first"] {
        let (first, second) = two_contacts();
        // The first store merges `b` into `a`; the second still holds `b`
        // and its note.
        apply(&first, own_changes(&second));
        let (merge, rest) = split_merge_group(own_changes(&first));
        match order {
            "one batch" => {
                apply(&second, own_changes(&first));
            }
            "survivor first" => {
                apply(&second, rest);
                apply(&second, merge);
            }
            _ => {
                apply(&second, merge);
                apply(&second, rest);
            }
        }

        assert_eq!(
            contacts(&second),
            [row(&["a", "x@example.org", "Bob"])],
            "{order}"
        );
        assert_eq!(
            notes(&second),
            [row(&["na", "a"]), row(&["nb", "a"])],
            "{order}"
        );
        exchange(&[&first, &second]);
        assert_eq!(notes(&first), notes(&second), "{order}");
        nothing_held(&[&first, &second]);
    }
}

#[test]
fn a_store_whose_copy_no_longer_collides_still_merges_it_on_the_delete() {
    let (first, second) = two_contacts();
    let third = open(&[CONTACTS, NOTES]);
    apply(&third, own_changes(&second));
    // Unaware of `a`, the third store gives `b` a phone; the merge's
    // delete is newer still.
    write(&third, "UPDATE contacts SET phone = '7' WHERE id = 'b'");
    exchange(&[&first, &second]);

    apply(&third, own_changes(&second));

    assert_eq!(
        query::<Option<String>>(&third, "SELECT id, phone FROM contacts"),
        [row(&["a", "7"])]
    );
    assert_eq!(notes(&third), [row(&["nb", "a"])]);
    exchange(&[&first, &second, &third]);
    for store in [&first, &second, &third] {
        assert_eq!(
            query::<Option<String>>(store, "SELECT id, phone FROM contacts"),
            [row(&["a", "7"])]
        );
    }
    nothing_held(&[&first, &second, &third]);
}

#[test]
fn the_survivor_ships_whole_with_the_merges_delete() {
    let stores = [
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
    ];
    let [origin, merging, second, holder] = &stores;
    write(
        second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'x@example.org', 'Bob')",
    );
    apply(holder, own_changes(second));
    write(
        holder,
        "INSERT INTO notes (id, contact_id) VALUES ('nh', 'b')",
    );
    // `a` is newer than every cell of `b`: the merge moves nothing.
    write(
        origin,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    apply(merging, own_changes(origin));
    apply(merging, own_changes(second));

    // The holder has never heard of `a` or of its origin.
    apply(holder, own_changes(merging));

    assert_eq!(contacts(holder), [row(&["a", "x@example.org", "Ann"])]);
    assert_eq!(notes(holder), [row(&["nh", "a"])]);
    nothing_held(&[holder]);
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
        assert_eq!(merge_deletes(store).len(), 1);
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
    // survivor when the merge reaches it.
    apply(&fourth, own_changes(&third));

    exchange(&[&first, &second, &third, &fourth]);

    for store in [&first, &second, &third, &fourth] {
        assert_eq!(contacts(store), Vec::<Vec<Option<String>>>::new());
    }
    nothing_held(&[&first, &second, &third, &fourth]);
}

#[test]
fn an_ordinary_delete_and_an_unrelated_insert_of_one_value_in_one_batch_do_not_merge() {
    let (first, second) = (open(&[CONTACTS]), open(&[CONTACTS]));
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('c', 'x@example.org', 'Cy')",
    );
    apply(&second, own_changes(&first));
    write(&first, "DELETE FROM contacts WHERE id = 'c'");
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('d', 'x@example.org', 'Di')",
    );

    let changes = own_changes(&first);
    assert!(
        changes
            .iter()
            .any(|c| c.column_name == MERGED_INTO_COLUMN && c.value.is_null()),
        "an ordinary delete ships `merged_into` as NULL"
    );

    let outcome = apply(&second, changes);

    assert_eq!(outcome.report.merged, 0);
    assert_eq!(contacts(&second), [row(&["d", "x@example.org", "Di"])]);
    assert!(merge_deletes(&second).is_empty());
    nothing_held(&[&second]);
}

#[test]
fn on_delete_cascade_deletes_nothing_on_a_receiver() {
    const CASCADING_NOTES: (&str, &str) = (
        "0002_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, \
         contact_id TEXT REFERENCES contacts(id) ON DELETE CASCADE, body TEXT);",
    );
    let (first, second) = (
        open(&[CONTACTS, CASCADING_NOTES]),
        open(&[CONTACTS, CASCADING_NOTES]),
    );
    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    write(
        &second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'x@example.org', 'Bob')",
    );
    write(
        &second,
        "INSERT INTO notes (id, contact_id) VALUES ('nb', 'b')",
    );
    // The first store merges `b` into `a`; the second still holds `b`.
    apply(&first, own_changes(&second));

    apply(&second, own_changes(&first));

    assert_eq!(notes(&second), [row(&["nb", "a"])]);
    exchange(&[&first, &second]);
    for store in [&first, &second] {
        assert_eq!(notes(store), [row(&["nb", "a"])]);
    }
    nothing_held(&[&first, &second]);
}
