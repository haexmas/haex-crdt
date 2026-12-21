//! A table is set up for sync when it has a primary key and no key column
//! admits `NULL`: a `NULL` names no row. The key may span several columns
//! and hold references to other rows; its values travel as the crate ships
//! them, and hiding them from a sync server is the transport's task.

use super::*;

fn setup(create: &str) -> Result<TriggerSetupResult, CrdtSetupError> {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute_batch(create).expect("create table");
    let tx = conn.unchecked_transaction().unwrap();
    ensure_crdt_columns(&tx, "items").unwrap();
    setup_triggers_for_table(&tx, "items", false)
}

/// The column a key error names, `missing` for a table without a key, or
/// `None` when setup succeeds.
fn refused_column(create: &str) -> Option<String> {
    match setup(create) {
        Err(CrdtSetupError::PrimaryKeyMissing { table_name }) => {
            assert_eq!(table_name, "items");
            Some("missing".into())
        }
        Err(CrdtSetupError::PrimaryKeyNullable {
            table_name,
            column_name,
        }) => {
            assert_eq!(table_name, "items");
            Some(column_name)
        }
        Ok(_) => None,
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn a_table_without_a_primary_key_is_refused() {
    assert_eq!(
        refused_column("CREATE TABLE items (title TEXT);"),
        Some("missing".into())
    );
}

#[test]
fn a_key_column_without_not_null_is_refused() {
    assert_eq!(
        refused_column("CREATE TABLE items (id TEXT PRIMARY KEY, title TEXT);"),
        Some("id".into())
    );
}

#[test]
fn a_key_of_several_columns_is_accepted() {
    assert_eq!(
        refused_column(
            "CREATE TABLE items (a TEXT NOT NULL, b TEXT NOT NULL, title TEXT, \
             PRIMARY KEY (a, b));"
        ),
        None
    );
}

#[test]
fn a_key_of_several_columns_with_one_that_admits_null_is_refused() {
    assert_eq!(
        refused_column(
            "CREATE TABLE items (a TEXT NOT NULL, b TEXT, title TEXT, PRIMARY KEY (a, b));"
        ),
        Some("b".into())
    );
}

#[test]
fn an_integer_column_in_a_key_of_several_columns_must_be_not_null() {
    // Only a single-column `INTEGER PRIMARY KEY` aliases the rowid.
    assert_eq!(
        refused_column(
            "CREATE TABLE items (a INTEGER, b TEXT NOT NULL, title TEXT, PRIMARY KEY (a, b));"
        ),
        Some("a".into())
    );
}

#[test]
fn a_key_that_is_a_foreign_key_is_accepted() {
    assert_eq!(
        refused_column(
            "CREATE TABLE parents (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL REFERENCES parents(id), \
             title TEXT);"
        ),
        None
    );
}

#[test]
fn a_key_of_two_foreign_keys_is_accepted() {
    assert_eq!(
        refused_column(
            "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE items (note_id TEXT NOT NULL REFERENCES notes(id), \
             tag_id TEXT NOT NULL, title TEXT, PRIMARY KEY (note_id, tag_id), \
             FOREIGN KEY (tag_id) REFERENCES tags(id));"
        ),
        None
    );
}

#[test]
fn a_foreign_key_in_another_column_is_accepted() {
    assert_eq!(
        refused_column(
            "CREATE TABLE parents (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, \
             parent_id TEXT REFERENCES parents(id), title TEXT);"
        ),
        None
    );
}

#[test]
fn a_key_declared_not_null_is_accepted() {
    assert_eq!(
        refused_column("CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);"),
        None
    );
}

#[test]
fn an_integer_primary_key_is_accepted() {
    // An alias of the rowid: SQLite gives a NULL a fresh rowid.
    assert_eq!(
        refused_column("CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT);"),
        None
    );
}

#[test]
fn a_without_rowid_table_is_accepted() {
    // SQLite refuses NULL in the key of a WITHOUT ROWID table.
    assert_eq!(
        refused_column("CREATE TABLE items (id TEXT PRIMARY KEY, title TEXT) WITHOUT ROWID;"),
        None
    );
}

#[test]
fn an_integer_primary_key_desc_without_not_null_is_refused() {
    // No alias of the rowid: SQLite keeps NULL possible there.
    assert_eq!(
        refused_column("CREATE TABLE items (id INTEGER PRIMARY KEY DESC, title TEXT);"),
        Some("id".into())
    );
}

#[test]
fn an_integer_primary_key_desc_declared_not_null_is_accepted() {
    assert_eq!(
        refused_column("CREATE TABLE items (id INTEGER PRIMARY KEY DESC NOT NULL, title TEXT);"),
        None
    );
}

#[test]
fn ambiguous_key_spellings_are_rejected_before_forwarding_or_delete_replay() {
    for key in [
        "id TEXT COLLATE NOCASE PRIMARY KEY NOT NULL",
        "id TEXT NOT NULL, PRIMARY KEY (id COLLATE RTRIM)",
        "id TEXT COLLATE NOCASE NOT NULL, PRIMARY KEY (id COLLATE BINARY)",
    ] {
        let sql = format!("CREATE TABLE items (title TEXT, {key});");
        let err = setup(&sql).unwrap_err();
        assert!(err.to_string().contains("BINARY"), "{err}");
    }
}

#[test]
fn a_join_needs_a_tracked_membership_column() {
    for extra in ["", "memo_no_sync TEXT,"] {
        let sql = format!(
            "CREATE TABLE items (a TEXT NOT NULL,b TEXT NOT NULL,{extra} PRIMARY KEY(a,b));"
        );
        assert!(setup(&sql).unwrap_err().to_string().contains("present"));
    }
    setup("CREATE TABLE items (a TEXT NOT NULL,b TEXT NOT NULL,present INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(a,b));").unwrap();
}
