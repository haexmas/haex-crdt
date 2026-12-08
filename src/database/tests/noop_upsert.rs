//! An `ON CONFLICT DO UPDATE` that sets a column to the value it already
//! holds still stamps that column's HLC, so the write wins LWW locally. It
//! must therefore ship, or a peer's concurrent value for the column survives
//! there while this store keeps its own.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

fn local_changes(db: &Database) -> Vec<ColumnChange> {
    db.scan_dirty_tables()
        .unwrap()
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

fn title(db: &Database) -> Option<String> {
    db.read(|ro| {
        ro.query_row("SELECT title FROM items WHERE id = 'a'", [], |r| r.get(0))
            .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn an_upsert_keeping_a_value_ships_and_both_stores_converge() {
    let a = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    let b = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    a.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', NULL)", &[]))
        .unwrap();
    b.apply_remote_changes(local_changes(&a)).unwrap();

    a.write(|tx| tx.execute("UPDATE items SET title = 'from a' WHERE id = 'a'", &[]))
        .unwrap();
    b.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title) VALUES ('a', NULL) \
             ON CONFLICT(id) DO UPDATE SET title = excluded.title",
            &[],
        )
    })
    .unwrap();
    let from_b = local_changes(&b);
    assert!(
        from_b.iter().any(|change| change.column_name == "title"),
        "the upsert stamped `title`, so it must ship: {from_b:?}"
    );

    let from_a = local_changes(&a);
    a.apply_remote_changes(from_b).unwrap();
    b.apply_remote_changes(from_a).unwrap();

    assert_eq!(title(&a), title(&b), "both stores must hold the same title");
}
