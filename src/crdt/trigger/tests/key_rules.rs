//! A table is set up for sync only when one column keys it, that column is
//! no foreign key, and it admits no `NULL`: keys travel unencrypted, so they
//! hold an id, never user data or a reference, and a `NULL` names no row.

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

fn refused_column(create: &str) -> Option<String> {
    match setup(create) {
        Err(CrdtSetupError::PrimaryKeyComposite { columns, .. }) => Some(columns),
        Err(CrdtSetupError::PrimaryKeyForeignKey { column_name, .. }) => {
            Some(format!("fk:{column_name}"))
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
fn a_key_column_without_not_null_is_refused() {
    assert_eq!(
        refused_column("CREATE TABLE items (id TEXT PRIMARY KEY, title TEXT);"),
        Some("id".into())
    );
}

#[test]
fn a_key_of_several_columns_is_refused() {
    assert_eq!(
        refused_column(
            "CREATE TABLE items (a TEXT NOT NULL, b TEXT NOT NULL, title TEXT, \
             PRIMARY KEY (a, b));"
        ),
        Some("a, b".into())
    );
}

#[test]
fn a_key_that_is_a_foreign_key_is_refused() {
    assert_eq!(
        refused_column(
            "CREATE TABLE parents (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL REFERENCES parents(id), \
             title TEXT);"
        ),
        Some("fk:id".into())
    );
}

#[test]
fn a_key_named_in_a_table_level_foreign_key_is_refused() {
    assert_eq!(
        refused_column(
            "CREATE TABLE parents (id TEXT PRIMARY KEY NOT NULL); \
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, \
             FOREIGN KEY (id) REFERENCES parents(id));"
        ),
        Some("fk:id".into())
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
