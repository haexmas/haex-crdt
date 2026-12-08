//! A replayed delete queues nothing new, and the same columns resent by
//! two stores apply once (spec 003, US4-6, US4-7, FR-021; T048).

use super::resend_support::{own_changes, rows, seeded, write, Row};
use crate::crdt::resend;
use crate::crdt::scanner::ColumnChange;
use crate::error::Error;

fn queued(db: &crate::Database) -> Vec<(String, String, String)> {
    db.with_locked_conn(|conn| {
        Ok(resend::due(conn, "items", None)
            .map_err(Error::from)?
            .into_iter()
            .map(|e| (e.row_key, e.column, e.delivered_at))
            .collect())
    })
    .unwrap()
}

fn resent(changes: Vec<ColumnChange>) -> Vec<ColumnChange> {
    changes
        .into_iter()
        .filter(|c| c.delivered_at.is_some())
        .collect()
}

#[test]
fn a_replayed_delete_queues_nothing_new() {
    let stores = seeded(super::resend_support::NULLABLE, 2);
    let (a, b) = (&stores[0], &stores[1]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let delete = own_changes(a, None);
    b.apply_remote_changes(delete.clone()).unwrap();
    let first = queued(b);
    assert_eq!(first.len(), 2);

    b.apply_remote_changes(delete).unwrap();

    assert_eq!(queued(b), first);
}

#[test]
fn the_same_columns_resent_by_two_stores_apply_once() {
    let stores = seeded(super::resend_support::NULLABLE, 3);
    let (a, b, c) = (&stores[0], &stores[1], &stores[2]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    // `c` has `b`'s edit before the delete, so it keeps the row too.
    c.apply_remote_changes(own_changes(b, None)).unwrap();
    let delete = own_changes(a, None);
    b.apply_remote_changes(delete.clone()).unwrap();
    c.apply_remote_changes(delete).unwrap();
    let (from_b, from_c) = (resent(own_changes(b, None)), resent(own_changes(c, None)));
    assert_eq!(from_b.len(), 2);
    assert_eq!(from_c.len(), 2);

    let first = a.apply_remote_changes(from_b).unwrap();
    let second = a.apply_remote_changes(from_c).unwrap();

    let expected: Vec<Row> = vec![("a".into(), Some("edited".into()), Some("b".into()))];
    assert_eq!(rows(a), expected);
    assert_eq!(first.report.applied, 2);
    assert_eq!(second.report.applied, 0);
    assert_eq!(second.report.skipped_stale, 2);
}

#[test]
fn a_second_delete_against_a_newer_edit_resends_the_row_again() {
    let stores = seeded(super::resend_support::NULLABLE, 2);
    let (a, b) = (&stores[0], &stores[1]);
    let mut relay = super::resend_support::Relay::new(&[a, b]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    relay.settle();
    let whole: Vec<Row> = vec![("a".into(), Some("edited".into()), Some("b".into()))];
    assert_eq!(rows(a), whole);

    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'again' WHERE id = 'a'");
    relay.settle();

    let whole: Vec<Row> = vec![("a".into(), Some("again".into()), Some("b".into()))];
    assert_eq!(rows(b), whole);
    assert_eq!(rows(a), whole);
}
