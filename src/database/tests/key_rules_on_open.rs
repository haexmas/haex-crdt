//! A store whose synced table breaks the key rules does not open, also when
//! its triggers are current and no migration is pending.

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
