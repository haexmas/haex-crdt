//! A write that changes how a value is stored, but not how SQLite compares
//! it (`1` to `1.0`), changes what a store ships, so it is stamped and signed
//! like any other change.

use super::super::*;
use super::resend_support::{verifies, write};
use super::{source, Fixture};

const UNTYPED: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, v);",
);

fn assert_rewrite_is_signed(schema: (&str, &str), before: &str, after: &str) {
    let db = Database::open(Fixture::with_source(source(&[schema])).config).unwrap();
    write(
        &db,
        &format!("INSERT INTO items (id, v) VALUES ('a', {before})"),
    );
    write(&db, &format!("UPDATE items SET v = {after} WHERE id = 'a'"));
    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    assert_eq!(changes.len(), 1);
    assert!(
        verifies(&changes[0]),
        "{before} -> {after}: the shipped value {} does not match its signature",
        changes[0].value
    );
}

#[test]
fn an_integer_rewritten_as_a_real_is_signed_again() {
    assert_rewrite_is_signed(UNTYPED, "1", "1.0");
}

#[test]
fn a_rewrite_keeping_value_and_type_keeps_the_write_time() {
    let db = Database::open(Fixture::with_source(source(&[UNTYPED])).config).unwrap();
    write(&db, "INSERT INTO items (id, v) VALUES ('a', 1)");
    let before = super::renamed_columns::hlcs(&db, "items", "a");

    write(&db, "UPDATE items SET v = 1 WHERE id = 'a'");

    assert_eq!(super::renamed_columns::hlcs(&db, "items", "a"), before);
}
