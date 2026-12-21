//! A synced table is set up only when every `UNIQUE` index other than its
//! key has a resolution: one nullable column to clear, or a name ending in
//! `_merge`. Partial and expression indexes are refused, merge index or
//! not. Each refusal names the table and the index.

use super::*;

fn setup(schema: &str) -> Result<TriggerSetupResult, CrdtSetupError> {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute_batch(schema).expect("create schema");
    let tx = conn.unchecked_transaction().unwrap();
    ensure_crdt_columns(&tx, "items").unwrap();
    setup_triggers_for_table(&tx, "items", false)
}

/// The index and reason of the refusal, or `None` when setup succeeds.
fn refusal(schema: &str) -> Option<(String, UniqueIndexReason)> {
    match setup(schema) {
        Ok(_) => None,
        Err(CrdtSetupError::UniqueIndexUnresolvable {
            table_name,
            index_name,
            reason,
        }) => {
            assert_eq!(table_name, "items");
            Some((index_name, reason))
        }
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

const TABLE: &str = "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, \
                     slug TEXT, code TEXT NOT NULL, email TEXT NOT NULL);";

fn with_index(index: &str) -> String {
    format!("{TABLE} {index}")
}

#[test]
fn a_plain_index_with_a_nullable_column_sets_up() {
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_slug ON items (slug);"
        )),
        None
    );
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_code_slug ON items (code, slug);"
        )),
        None,
        "one nullable column is enough"
    );
    assert_eq!(
        refusal("CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE);"),
        None,
        "an inline UNIQUE on a nullable column"
    );
}

#[test]
fn a_not_null_index_named_merge_sets_up() {
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_email_merge ON items (email);"
        )),
        None
    );
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_code_email_merge ON items (code, email);"
        )),
        None
    );
}

#[test]
fn a_redundant_unique_index_on_the_primary_key_sets_up() {
    assert_eq!(
        refusal(
            "CREATE TABLE items (id TEXT COLLATE BINARY PRIMARY KEY NOT NULL); \
             CREATE UNIQUE INDEX items_id ON items (id COLLATE BINARY);"
        ),
        None
    );
}

#[test]
fn a_unique_index_on_the_primary_key_with_a_different_collation_is_refused() {
    assert_eq!(
        refusal(
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL); \
             CREATE UNIQUE INDEX items_id ON items (id COLLATE NOCASE);"
        ),
        Some(("items_id".into(), UniqueIndexReason::NotNullWithoutMerge))
    );
}

#[test]
fn a_not_null_index_with_another_name_is_refused() {
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_email ON items (email);"
        )),
        Some(("items_email".into(), UniqueIndexReason::NotNullWithoutMerge))
    );
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_code_email ON items (code, email);"
        )),
        Some((
            "items_code_email".into(),
            UniqueIndexReason::NotNullWithoutMerge
        ))
    );
}

/// The `TEXT` key has the table's first autoindex, the `UNIQUE` the second.
#[test]
fn an_inline_unique_on_not_null_columns_is_refused() {
    assert_eq!(
        refusal("CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL UNIQUE);"),
        Some((
            "sqlite_autoindex_items_2".into(),
            UniqueIndexReason::NotNullWithoutMerge
        ))
    );
    assert_eq!(
        refusal(
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, \
             b TEXT NOT NULL, UNIQUE (a, b));"
        ),
        Some((
            "sqlite_autoindex_items_2".into(),
            UniqueIndexReason::NotNullWithoutMerge
        ))
    );
}

#[test]
fn a_nullable_index_named_merge_sets_up() {
    assert_eq!(
        refusal(&with_index(
            "CREATE UNIQUE INDEX items_slug_merge ON items (slug);"
        )),
        None
    );
}

#[test]
fn a_partial_index_is_refused_merge_index_or_not() {
    for name in ["items_slug", "items_slug_merge"] {
        assert_eq!(
            refusal(&with_index(&format!(
                "CREATE UNIQUE INDEX {name} ON items (slug) WHERE slug IS NOT NULL;"
            ))),
            Some((name.into(), UniqueIndexReason::Partial))
        );
    }
}

#[test]
fn an_expression_index_is_refused_merge_index_or_not() {
    for name in ["items_slug", "items_slug_merge"] {
        assert_eq!(
            refusal(&with_index(&format!(
                "CREATE UNIQUE INDEX {name} ON items (lower(slug));"
            ))),
            Some((name.into(), UniqueIndexReason::Expression))
        );
    }
}

#[test]
fn the_key_and_a_plain_index_are_no_unique_rule_matter() {
    assert_eq!(
        refusal(
            "CREATE TABLE items (a TEXT NOT NULL, b TEXT NOT NULL, title TEXT, \
             PRIMARY KEY (a, b)); CREATE INDEX items_title ON items (title);"
        ),
        None
    );
}

#[test]
fn the_refusal_names_table_and_index() {
    let err = setup(&with_index(
        "CREATE UNIQUE INDEX items_email ON items (email);",
    ))
    .expect_err("refused");
    let message = err.to_string();
    assert!(message.contains("items"), "{message}");
    assert!(message.contains("items_email"), "{message}");
    assert!(message.contains("_merge"), "{message}");
}
