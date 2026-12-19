//! A store whose synced table breaks the key rules does not open, also when
//! its triggers are current and no migration is pending. A key of several
//! columns, and one holding references to other rows, opens.

use super::super::*;
use super::sign_upgrade::raw;
use super::{source, Fixture};
use crate::crdt::trigger::CrdtSetupError;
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
