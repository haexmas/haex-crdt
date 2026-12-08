//! A row whose insert is spread over transaction groups that arrive in
//! different batches is held until it is complete (spec 002, US1-1, US1-2,
//! FR-004).

use super::held_support::{assert_accounted, flat, store, GrowingSource};
use crate::crdt::apply::SkipReason;
use crate::HeldReason;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT);",
);

/// B inserts `a` (HLC1) and later changes only its title (HLC2), so the
/// group of HLC1 carries `body` alone and the title travels in HLC2.
fn sender() -> super::held_support::Store {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, body) VALUES ('a', 'first', 'text')");
    b.write("UPDATE items SET title = 'second' WHERE id = 'a'");
    b
}

#[test]
fn the_first_group_of_a_row_is_held_until_the_rest_arrives() {
    let b = sender();
    let groups = b.groups(&["items"]);
    assert_eq!(
        groups.len(),
        2,
        "body in the first group, title in the second"
    );
    let a = store(GrowingSource::with(&[ITEMS]));

    let first = a.db.apply_remote_changes(groups[0].clone()).unwrap();

    assert_eq!(first.groups.held.len(), 1);
    assert_eq!(
        first.groups.held[0].reason,
        HeldReason::IncompleteRow {
            table: "items".into()
        }
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 0);
    assert_accounted(&first, groups[0].len(), 0);

    let second = a.db.apply_remote_changes(groups[1].clone()).unwrap();

    assert_eq!(second.groups.released.len(), 1);
    assert!(second.groups.held.is_empty());
    assert!(a.held().is_empty());
    assert_eq!(
        a.text("SELECT title || '/' || body FROM items WHERE id = 'a'"),
        Some("second/text".into())
    );
    assert_accounted(&second, groups[1].len(), groups[0].len());
}

#[test]
fn both_groups_in_one_batch_apply_without_holding() {
    let b = sender();
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));

    let outcome = a.db.apply_remote_changes(flat(&groups)).unwrap();

    assert!(outcome.groups.held.is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 1);
}

#[test]
fn other_groups_of_the_batch_apply_while_one_is_held() {
    let b = sender();
    b.write("INSERT INTO items (id, title) VALUES ('other', 'complete')");
    let groups = b.groups(&["items"]);
    assert_eq!(groups.len(), 3);
    let a = store(GrowingSource::with(&[ITEMS]));

    let outcome =
        a.db.apply_remote_changes(flat(&[groups[0].clone(), groups[2].clone()]))
            .unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'other'"), 1);
}

#[test]
fn a_group_with_one_incomplete_row_writes_none_of_its_rows() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'x')");
    // One transaction: a new complete row, and the body of `a`, whose title
    // was set in an earlier group.
    b.db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('b', 'y')", &[])?;
        tx.execute("UPDATE items SET body = 'later' WHERE id = 'a'", &[])
    })
    .unwrap();
    b.write("UPDATE items SET title = 'z' WHERE id = 'a'");
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));

    // The middle group alone: `b` is complete, `a` lacks its title.
    let middle = groups
        .iter()
        .find(|g| g.iter().any(|c| c.row_pks.contains("\"b\"")))
        .unwrap()
        .clone();
    let outcome = a.db.apply_remote_changes(middle).unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    assert_eq!(
        a.count("SELECT COUNT(*) FROM items"),
        0,
        "the group is held whole"
    );
    assert!(outcome
        .skipped
        .iter()
        .all(|s| !matches!(s.reason, SkipReason::Constraint(_))));
}
