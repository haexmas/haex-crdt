//! A store whose synced table breaks the key rules does not open, also when
//! its triggers are current and no migration is pending. A key of several
//! columns, and one holding references to other rows, opens. A `UNIQUE`
//! index no rule can resolve refuses the open like a key that breaks them,
//! and a write that creates one is refused.

use super::super::*;
use super::sign_upgrade::raw;
use super::{source, Fixture};
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

#[test]
fn a_key_that_admits_null_refuses_the_open_of_a_current_store() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    drop(Database::open(fx.config.clone()).unwrap());
    // As a store set up before the rule looks: the same table without
    // NOT NULL on its key, triggers in place.
    let conn = raw(&fx);
    conn.execute_batch(
        "PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET sql = replace(sql, 'PRIMARY KEY NOT NULL', 'PRIMARY KEY')
          WHERE type = 'table' AND name = 'items';
         PRAGMA writable_schema = OFF;",
    )
    .unwrap();
    drop(conn);

    let err = Database::open(fx.config.clone())
        .err()
        .expect("the open must fail");

    assert!(
        matches!(
            err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::PrimaryKeyNullable { .. }
            ))
        ),
        "{err:?}"
    );
}

const NOTE_TAGS: [(&str, &str); 2] = [
    (
        "0001_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
    ),
    (
        "0002_note_tags",
        "CREATE TABLE note_tags (note_id TEXT NOT NULL REFERENCES notes(id), \
         tag TEXT NOT NULL, label TEXT, PRIMARY KEY (note_id, tag));",
    ),
];

#[test]
fn a_key_of_several_columns_holding_a_reference_opens_and_opens_again() {
    let fx = Fixture::with_source(source(&NOTE_TAGS));
    drop(Database::open(fx.config.clone()).unwrap());

    Database::open(fx.config.clone()).expect("a current store opens again");
}

#[test]
fn a_key_of_several_columns_with_one_that_admits_null_refuses_the_open() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (a TEXT NOT NULL, b TEXT, title TEXT, PRIMARY KEY (a, b));",
    )]));

    let err = Database::open(fx.config.clone())
        .err()
        .expect("the open must fail");

    assert!(
        matches!(
            &err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::PrimaryKeyNullable { column_name, .. }
            )) if column_name == "b"
        ),
        "{err:?}"
    );
}

#[test]
fn a_unique_index_without_a_resolution_refuses_the_open_of_a_current_store() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, email TEXT UNIQUE);",
    )]));
    drop(Database::open(fx.config.clone()).unwrap());
    // As a store set up before the rule looks: the same table with its
    // UNIQUE column NOT NULL, triggers in place.
    let conn = raw(&fx);
    conn.execute_batch(
        "PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET sql = replace(sql, 'email TEXT UNIQUE', 'email TEXT NOT NULL UNIQUE')
          WHERE type = 'table' AND name = 'items';
         PRAGMA writable_schema = OFF;",
    )
    .unwrap();
    drop(conn);

    let err = Database::open(fx.config.clone())
        .err()
        .expect("the open must fail");

    assert!(
        matches!(
            &err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::UniqueIndexUnresolvable {
                    table_name,
                    index_name,
                    reason: UniqueIndexReason::NotNullWithoutMerge,
                }
            )) if table_name == "items" && index_name == "sqlite_autoindex_items_2"
        ),
        "{err:?}"
    );
}

const ITEMS_WITH_EMAIL: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL);",
);

#[test]
fn a_write_creating_a_unique_index_without_a_resolution_is_refused() {
    let fx = Fixture::with_source(source(&[ITEMS_WITH_EMAIL]));
    let db = Database::open(fx.config.clone()).unwrap();

    let err = db
        .write(|tx| tx.execute("CREATE UNIQUE INDEX items_email ON items (email)", &[]))
        .expect_err("the write must fail");

    assert!(
        matches!(
            &err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::UniqueIndexUnresolvable {
                    index_name,
                    reason: UniqueIndexReason::NotNullWithoutMerge,
                    ..
                }
            )) if index_name == "items_email"
        ),
        "{err:?}"
    );
    drop(db);
    Database::open(fx.config.clone()).expect("the refused index left nothing behind");
}

#[test]
fn a_write_creating_a_merge_index_succeeds() {
    let fx = Fixture::with_source(source(&[ITEMS_WITH_EMAIL]));
    let db = Database::open(fx.config.clone()).unwrap();

    db.write(|tx| {
        tx.execute(
            "CREATE UNIQUE INDEX items_email_merge ON items (email)",
            &[],
        )
    })
    .expect("a merge index is accepted");
    drop(db);
    Database::open(fx.config.clone()).expect("and the store opens again");
}

#[test]
fn a_write_on_a_non_ascii_table_name_checks_and_rolls_back_an_invalid_index() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE \"ÄItems\" (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL);",
    )]));
    let db = Database::open(fx.config.clone()).unwrap();

    let err = db
        .write(|tx| tx.execute("CREATE UNIQUE INDEX items_email ON \"ÄItems\" (email)", &[]))
        .expect_err("the write must reject an unresolvable unique index");

    assert!(
        matches!(
            &err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::UniqueIndexUnresolvable {
                    table_name,
                    index_name,
                    reason: UniqueIndexReason::NotNullWithoutMerge,
                }
            )) if table_name == "ÄItems" && index_name == "items_email"
        ),
        "{err:?}"
    );
    drop(db);
    Database::open(fx.config.clone()).expect("the refused index left nothing behind");
}
