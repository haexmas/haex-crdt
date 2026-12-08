//! A resend that reaches the deleting store before the newer write: the
//! delivery carries the newer column itself, so the row comes back whole in
//! any order; a delivery that still lacks a required cell keeps the row
//! held until the cell arrives (spec 003, US4-3, US4-5, FR-019; T046).

use super::resend_support::{own_changes, rows, seeded, write, Row, NOT_NULL};
use crate::crdt::scanner::ColumnChange;
use crate::HeldReason;

fn whole_row() -> Vec<Row> {
    vec![("a".into(), Some("edited".into()), Some("b".into()))]
}

/// Stores `a` and `b` after `a` deleted the row, `b` edited its title and
/// applied the delete, with `b`'s own write and its resend delivery.
struct Kept {
    stores: Vec<crate::Database>,
    edit: Vec<ColumnChange>,
    resend: Vec<ColumnChange>,
}

fn kept() -> Kept {
    let stores = seeded(NOT_NULL, 2);
    let (a, b) = (&stores[0], &stores[1]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    b.apply_remote_changes(own_changes(a, None)).unwrap();
    let (resend, edit): (Vec<_>, Vec<_>) = own_changes(b, None)
        .into_iter()
        .partition(|c| c.delivered_at.is_some());
    Kept {
        stores,
        edit,
        resend,
    }
}

#[test]
fn a_resend_before_the_newer_write_brings_the_whole_row_back() {
    let k = kept();
    let a = &k.stores[0];

    let outcome = a.apply_remote_changes(k.resend.clone()).unwrap();

    assert!(outcome.groups.held.is_empty());
    assert_eq!(rows(a), whole_row());
    // The newer write arriving afterwards changes nothing.
    let outcome = a.apply_remote_changes(k.edit.clone()).unwrap();
    assert_eq!(outcome.report.applied, 0);
    assert_eq!(rows(a), whole_row());
}

#[test]
fn a_resend_lacking_a_required_cell_keeps_the_row_held_until_it_arrives() {
    let k = kept();
    let (a, b) = (&k.stores[0], &k.stores[1]);
    let delivered_at = k.resend[0].delivered_at.clone().unwrap();
    let (body, title): (Vec<_>, Vec<_>) = k
        .resend
        .iter()
        .cloned()
        .partition(|c| c.column_name == "body");

    a.apply_remote_changes(title).unwrap();

    // US4-5: the row is held whole, under the delivery of `b`.
    assert_eq!(rows(a), Vec::<Row>::new());
    let held = a.held_groups().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].origin, b.device_id());
    assert_eq!(held[0].hlc, delivered_at);
    assert_eq!(
        held[0].reason,
        HeldReason::IncompleteRow {
            table: "items".into()
        }
    );

    // The missing cell in a later delivery completes it.
    let later = b.hlc().new_timestamp().unwrap().to_string();
    let body: Vec<ColumnChange> = body
        .into_iter()
        .map(|c| ColumnChange {
            delivered_at: Some(later.clone()),
            ..c
        })
        .collect();
    a.apply_remote_changes(body).unwrap();

    assert_eq!(rows(a), whole_row());
    assert!(a.held_groups().unwrap().is_empty());
}
