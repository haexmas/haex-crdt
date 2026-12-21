//! Pins the documented limitation that a primary-key-only synced table has
//! no column to ship, while a table with one non-key column does ship.

use super::super::*;
use super::{source, Fixture};

const LINKS: (&str, &str) = (
    "0001_links",
    "CREATE TABLE links (id TEXT PRIMARY KEY NOT NULL);",
);
const LINKS_WITH_COLUMN: (&str, &str) = (
    "0001_links",
    "CREATE TABLE links (id TEXT PRIMARY KEY NOT NULL, note TEXT);",
);

fn scanned(migration: (&'static str, &'static str)) -> usize {
    let fx = Fixture::with_source(source(&[migration]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO links (id) VALUES ('x')", &[]))
        .unwrap();
    db.scan_table_for_local_changes("links", None, ScanFilters::default())
        .unwrap()
        .len()
}

#[test]
fn a_primary_key_only_table_ships_nothing_and_a_non_key_column_fixes_it() {
    assert_eq!(scanned(LINKS), 0);
    assert_eq!(scanned(LINKS_WITH_COLUMN), 1);
}

#[test]
fn the_documented_membership_default_ships_when_only_the_keys_are_inserted() {
    let schema = [("0001_links","CREATE TABLE links (a TEXT NOT NULL, b TEXT NOT NULL, present INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(a,b));")];
    let db = super::merge_rows::open(&schema);
    super::unique_conflict::write(&db, "INSERT INTO links (a,b) VALUES ('x','y')");
    let changes = db
        .scan_table_for_local_changes("links", None, ScanFilters::default())
        .unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].column_name, "present");
    assert_eq!(changes[0].value, serde_json::json!(1));
    let target = super::merge_rows::open(&schema);
    let outcome = target.apply_remote_changes(changes).unwrap();
    assert_eq!(outcome.report.applied, 1);
    assert_eq!(super::merge_rows::count(&target, "links"), 1);
}
