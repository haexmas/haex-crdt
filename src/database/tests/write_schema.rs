//! Schema changes through the unguarded `Database::write`: a synced table it
//! creates gets its triggers in the same transaction, and no write may add,
//! drop or rename a CRDT metadata column.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::db::error::DatabaseError;
use crate::error::Error;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);

fn trigger_count(db: &Database, table: &str) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1",
            [table],
            |r| r.get(0),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn a_table_created_in_a_write_gets_its_triggers_in_that_transaction() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute(
            "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT)",
            &[],
        )?;
        tx.execute("INSERT INTO notes (id, body) VALUES ('n1', 'x')", &[])
    })
    .unwrap();

    assert_eq!(trigger_count(&db, "notes"), 3);
    assert!(db
        .scan_dirty_tables()
        .unwrap()
        .contains(&"notes".to_string()));
}

#[test]
fn a_column_added_in_a_write_is_tracked_by_the_update_trigger() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, body) VALUES ('r1', 'a')", &[]))
        .unwrap();
    db.write(|tx| tx.execute("ALTER TABLE items ADD COLUMN note TEXT", &[]))
        .unwrap();
    db.write(|tx| tx.execute("UPDATE items SET note = 'n' WHERE id = 'r1'", &[]))
        .unwrap();

    // The ALTER gives the new column a baseline HLC; a stale update trigger
    // would leave it there instead of recording the UPDATE's HLC.
    let (note_hlc, row_hlc): (Option<String>, String) = db
        .with_locked_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT json_extract({COLUMN_HLCS_COLUMN}, '$.note'), \
                     {HLC_TIMESTAMP_COLUMN} FROM items"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Error::from)
        })
        .unwrap();
    assert_eq!(
        note_hlc.as_deref(),
        Some(row_hlc.as_str()),
        "the update trigger must record the UPDATE's HLC for the added column"
    );
}

#[test]
fn altering_a_crdt_metadata_column_is_refused() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    for sql in [
        format!("ALTER TABLE items DROP COLUMN {HLC_TIMESTAMP_COLUMN}"),
        format!(
            "ALTER TABLE items RENAME COLUMN {} TO sigs",
            COLUMN_SIGS_COLUMN.to_ascii_uppercase()
        ),
        format!("ALTER TABLE items ADD COLUMN \"{HLC_TIMESTAMP_COLUMN}\" TEXT"),
    ] {
        let err = db.write(|tx| tx.execute(&sql, &[])).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Database(DatabaseError::CrdtMetaColumnWriteForbidden { .. })
            ),
            "`{sql}`: got {err:?}"
        );
    }
    assert_eq!(trigger_count(&db, "items"), 3);
}
