//! A consumer migration that renames a synced table: the signature of a
//! value covers its table's name, so every value the table ships must
//! verify under the new name afterwards (spec 003).

use super::super::*;
use super::resend_support::{verifies, write};
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const RENAME: (&str, &str) = ("0002_things", "ALTER TABLE items RENAME TO things;");

fn shipped(db: &Database, table: &str) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes(table, None, ScanFilters::default())
        .unwrap()
}

#[test]
fn the_values_of_a_table_a_migration_renamed_on_open_still_verify() {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    assert!(shipped(&db, "items").iter().all(verifies));
    drop(db);

    fx.config.migration_source = source(&[ITEMS, RENAME]);
    let db = Database::open(fx.config.clone()).unwrap();

    // Each column as it is stored, and once more as a resend.
    let changes = shipped(&db, "things");
    assert_eq!(changes.len(), 4);
    for change in &changes {
        assert!(verifies(change), "`{}` does not verify", change.column_name);
    }
}
