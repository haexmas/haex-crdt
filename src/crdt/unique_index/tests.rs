//! What [`unique_indexes`] reads from each shape of `UNIQUE` index.

use rusqlite::Connection;

use super::*;

fn indexes(schema: &str) -> Vec<UniqueIndex> {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    conn.execute_batch(schema).expect("create schema");
    unique_indexes(&conn, "items").expect("read indexes")
}

fn only(schema: &str) -> UniqueIndex {
    let mut found = indexes(schema);
    assert_eq!(found.len(), 1, "{schema}");
    found.remove(0)
}

fn column_names(index: &UniqueIndex) -> Vec<&str> {
    index.columns.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn an_inline_unique_is_an_autoindex_and_never_a_merge_index() {
    let index = only(
        "CREATE TABLE items_merge (id TEXT PRIMARY KEY NOT NULL); \
         CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE);",
    );
    assert!(
        index.name.starts_with("sqlite_autoindex_items"),
        "{}",
        index.name
    );
    assert!(!index.is_merge);
    assert_eq!(column_names(&index), ["slug"]);
    assert!(!index.partial);
    assert!(!index.has_expression);
}

#[test]
fn a_created_index_named_merge_is_a_merge_index() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL); \
         CREATE UNIQUE INDEX items_email_merge ON items (email);",
    );
    assert_eq!(index.name, "items_email_merge");
    assert!(index.is_merge);
    assert_eq!(column_names(&index), ["email"]);
}

#[test]
fn a_partial_index_is_read_and_marked() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT); \
         CREATE UNIQUE INDEX items_slug ON items (slug) WHERE slug IS NOT NULL;",
    );
    assert!(index.partial);
    assert!(!index.has_expression);
    assert_eq!(column_names(&index), ["slug"]);
}

#[test]
fn an_expression_index_is_read_and_marked() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT, code TEXT); \
         CREATE UNIQUE INDEX items_slug ON items (lower(slug), code);",
    );
    assert!(index.has_expression);
    assert!(!index.partial);
    assert_eq!(
        column_names(&index),
        ["code"],
        "an expression adds no column"
    );
}

#[test]
fn an_index_collation_is_read() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT, code TEXT COLLATE RTRIM); \
         CREATE UNIQUE INDEX items_slug ON items (slug COLLATE NOCASE, code);",
    );
    let collations: Vec<&str> = index.columns.iter().map(|c| c.collation.as_str()).collect();
    assert_eq!(collations, ["NOCASE", "RTRIM"]);
}

#[test]
fn nullable_lists_only_the_columns_that_admit_null() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT, \
         UNIQUE (a, b));",
    );
    assert_eq!(column_names(&index), ["a", "b"]);
    assert_eq!(index.nullable, ["b"]);

    let required = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, \
         UNIQUE (a, b));",
    );
    assert!(required.nullable.is_empty());
}

#[test]
fn the_key_index_is_left_out() {
    assert!(
        indexes("CREATE TABLE items (a TEXT NOT NULL, b TEXT NOT NULL, PRIMARY KEY (a, b));")
            .is_empty()
    );
    assert!(indexes("CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);").is_empty());
}

#[test]
fn a_separate_index_with_the_primary_keys_collation_is_redundant() {
    let index = only(
        "CREATE TABLE items (id TEXT COLLATE NOCASE PRIMARY KEY NOT NULL); \
         CREATE UNIQUE INDEX items_id ON items (id COLLATE NOCASE);",
    );
    assert!(index.redundant_with_primary_key);
}

#[test]
fn a_separate_index_with_a_different_primary_key_collation_is_not_redundant() {
    let index = only(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL); \
         CREATE UNIQUE INDEX items_id ON items (id COLLATE NOCASE);",
    );
    assert!(!index.redundant_with_primary_key);
}
