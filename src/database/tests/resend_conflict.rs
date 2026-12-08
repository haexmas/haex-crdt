//! A delete against a newer update of one column, synced through a relay:
//! the deleting store gets the whole row back, under the original HLCs and
//! signatures, and no column carries an HLC that no write created (spec 003,
//! US4-1, US4-2, US4-4, FR-017, FR-018, FR-020; T045).

use std::collections::BTreeSet;

use super::resend_support::{
    all_changes, own_changes, rows, seeded, verifies, write, written, Relay, Row, NOT_NULL,
    NULLABLE,
};
use crate::crdt::scanner::ColumnChange;

fn whole_row() -> Vec<Row> {
    vec![("a".into(), Some("edited".into()), Some("b".into()))]
}

fn delete_against_newer_edit(schema: (&str, &str)) {
    let stores = seeded(schema, 2);
    let (a, b) = (&stores[0], &stores[1]);
    let seed = own_changes(a, None);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let edit = own_changes(b, None);

    Relay::new(&[a, b]).settle();

    // US4-1: both hold the whole row.
    assert_eq!(rows(a), whole_row());
    assert_eq!(rows(b), whole_row());

    // US4-2, FR-020: the deleting store holds `body` under its original HLC
    // and a signature that verifies.
    for store in [a, b] {
        let changes = all_changes(store);
        let body = written(&changes, "body");
        assert_eq!(body.hlc_timestamp, written(&seed, "body").hlc_timestamp);
        assert!(verifies(body), "`body` does not verify");
        assert!(changes.iter().all(verifies));
    }

    // US4-4, FR-017: every HLC a column holds was made by a write.
    let writes: BTreeSet<&str> = seed
        .iter()
        .chain(&edit)
        .map(|c| c.hlc_timestamp.as_str())
        .collect();
    for store in [a, b] {
        for change in all_changes(store) {
            assert!(
                writes.contains(change.hlc_timestamp.as_str()),
                "{} carries {}, which no write made",
                change.column_name,
                change.hlc_timestamp
            );
        }
    }
}

#[test]
fn the_deleting_store_gets_the_whole_row_back_through_a_relay() {
    delete_against_newer_edit(NULLABLE);
}

#[test]
fn the_deleting_store_gets_a_row_with_not_null_columns_back() {
    delete_against_newer_edit(NOT_NULL);
}

#[test]
fn the_resend_ships_once_per_delivery() {
    let stores = seeded(NULLABLE, 2);
    let (a, b) = (&stores[0], &stores[1]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let mut relay = Relay::new(&[a, b]);
    relay.settle();

    let resent: Vec<ColumnChange> = own_changes(b, None)
        .into_iter()
        .filter(|c| c.delivered_at.is_some())
        .collect();
    let deliveries: BTreeSet<&str> = resent.iter().map(ColumnChange::delivery_hlc).collect();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(resent.len(), 2);
}
