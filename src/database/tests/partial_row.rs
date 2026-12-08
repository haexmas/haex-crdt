//! A row that arrives in parts, as across the pages of a pull, and is
//! written locally before the rest arrives. The columns still on their way
//! were never written on the receiving store, so its write must not ship
//! them: the empty values would override the real ones on the sender.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

type Row = (String, Option<String>, Option<String>);

fn open() -> Database {
    Database::open(
        Fixture::with_source(source(&[(
            "0001_items",
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
        )]))
        .config,
    )
    .unwrap()
}

fn own_changes(db: &Database) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    db.scan_table_for_local_changes("items", None, filters)
        .unwrap()
}

fn rows(db: &Database) -> Vec<Row> {
    db.read(|ro| {
        ro.query_map("SELECT id, title, body FROM items ORDER BY id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn a_write_before_the_rest_of_a_row_arrives_ships_only_what_it_wrote() {
    let (a, b) = (open(), open());
    a.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
            &[],
        )
    })
    .unwrap();
    let (title, body): (Vec<_>, Vec<_>) = own_changes(&a)
        .into_iter()
        .partition(|c| c.column_name == "title");

    b.apply_remote_changes(title).unwrap();
    b.write(|tx| tx.execute("UPDATE items SET title = 'edited' WHERE id = 'a'", &[]))
        .unwrap();
    let from_b = own_changes(&b);
    b.apply_remote_changes(body).unwrap();
    a.apply_remote_changes(from_b.clone()).unwrap();

    assert_eq!(
        from_b
            .iter()
            .map(|c| c.column_name.as_str())
            .collect::<Vec<_>>(),
        ["title"],
        "only the column the write touched ships"
    );
    let expected = vec![("a".into(), Some("edited".into()), Some("b".into()))];
    assert_eq!(rows(&b), expected);
    assert_eq!(rows(&a), expected);
}
