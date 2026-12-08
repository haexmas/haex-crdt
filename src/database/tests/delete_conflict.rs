//! A delete on one store against a concurrent update of the same row on
//! another. An update that changes no value ships nothing and loses to the
//! delete everywhere.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const NULLABLE: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);

type Row = (String, Option<String>, Option<String>);

fn open(schema: (&str, &str)) -> Database {
    Database::open(Fixture::with_source(source(&[schema])).config).unwrap()
}

/// What a relay forwards: this store's own changes.
fn own_changes(db: &Database) -> Vec<ColumnChange> {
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

fn write(db: &Database, sql: &str) {
    db.write(|tx| tx.execute(sql, &[])).unwrap();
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

/// Two stores sharing the row `a`, then each one's later writes exchanged.
fn shared(schema: (&str, &str)) -> (Database, Database) {
    let (a, b) = (open(schema), open(schema));
    write(
        &a,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    b.apply_remote_changes(own_changes(&a)).unwrap();
    (a, b)
}

fn exchange(a: &Database, b: &Database) {
    let (from_a, from_b) = (own_changes(a), own_changes(b));
    a.apply_remote_changes(from_b).unwrap();
    b.apply_remote_changes(from_a).unwrap();
}

#[test]
fn an_update_changing_no_value_loses_to_an_older_delete_on_both_stores() {
    let (a, b) = shared(NULLABLE);
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 't' WHERE id = 'a'");

    exchange(&a, &b);

    assert_eq!(rows(&a), Vec::<Row>::new());
    assert_eq!(rows(&b), Vec::<Row>::new());
}
