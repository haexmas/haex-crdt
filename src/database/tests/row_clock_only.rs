//! A row written before column clocks existed ships every column under its
//! row clock. Giving one column a clock of its own must not take the others
//! out of the scan.

use rusqlite::params;

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, HLC_TIMESTAMP_COLUMN};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const ADD_SLUG: (&str, &str) = (
    "0002_slug",
    "ALTER TABLE items ADD COLUMN slug TEXT DEFAULT 's';",
);

/// A store with one row whose map of column clocks is `map`. Returns the
/// row's clock.
fn store_with_row(map: Option<&str>) -> (Fixture, Database, String) {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('r1', 't', 'b')",
            &[],
        )
    })
    .unwrap();
    let clock = db
        .with_locked_conn(|conn| {
            conn.execute(
                &format!("UPDATE items SET {COLUMN_HLCS_COLUMN} = ?1"),
                params![map],
            )?;
            Ok(conn.query_row(
                &format!("SELECT {HLC_TIMESTAMP_COLUMN} FROM items"),
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    (fx, db, clock)
}

/// Each column the store ships with its clock, all of them verified.
fn shipped(db: &Database) -> Vec<(String, String)> {
    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    assert!(changes.iter().all(super::resend_support::verifies));
    let mut columns: Vec<_> = changes
        .into_iter()
        .map(|c| (c.column_name, c.hlc_timestamp))
        .collect();
    columns.sort();
    columns
}

fn clock_of<'a>(columns: &'a [(String, String)], name: &str) -> Option<&'a str> {
    columns
        .iter()
        .find(|(column, _)| column == name)
        .map(|(_, clock)| clock.as_str())
}

#[test]
fn a_column_added_on_open_leaves_the_others_under_the_row_clock() {
    for map in [None, Some("{}")] {
        let (fx, db, clock) = store_with_row(map);
        drop(db);
        let db = Database::open(DatabaseConfig {
            migration_source: source(&[ITEMS, ADD_SLUG]),
            ..fx.config.clone()
        })
        .unwrap();

        let columns = shipped(&db);

        assert_eq!(clock_of(&columns, "title"), Some(clock.as_str()), "{map:?}");
        assert_eq!(clock_of(&columns, "body"), Some(clock.as_str()), "{map:?}");
        let slug = clock_of(&columns, "slug").expect("the added column ships");
        assert_ne!(
            slug, clock,
            "{map:?}: the default is no write of this store"
        );
    }
}

#[test]
fn an_edit_leaves_the_other_columns_under_the_row_clock() {
    for map in [None, Some("{}")] {
        for edit in [
            "UPDATE items SET title = 'new' WHERE id = 'r1'",
            "INSERT INTO items (id, title) VALUES ('r1', 'new') \
             ON CONFLICT (id) DO UPDATE SET title = excluded.title",
        ] {
            let (_fx, db, clock) = store_with_row(map);
            db.write(|tx| tx.execute(edit, &[])).unwrap();

            let columns = shipped(&db);

            assert_eq!(
                clock_of(&columns, "body"),
                Some(clock.as_str()),
                "{map:?}: {edit}"
            );
            let title = clock_of(&columns, "title").expect("the edit ships");
            assert_ne!(title, clock, "{map:?}: {edit}");
        }
    }
}

#[test]
fn an_edit_does_not_ship_a_column_a_partial_row_never_received() {
    let (_fx, db, clock) = store_with_row(Some("{}"));
    db.with_locked_conn(|conn| {
        conn.execute(
            &format!("UPDATE items SET {COLUMN_HLCS_COLUMN} = json_object('title', ?1)"),
            params![clock],
        )?;
        Ok(())
    })
    .unwrap();

    db.write(|tx| tx.execute("UPDATE items SET title = 'new' WHERE id = 'r1'", &[]))
        .unwrap();

    assert_eq!(clock_of(&shipped(&db), "body"), None);
}

/// Losing its only clock does not turn a partial row into one whose columns
/// all carry the row clock.
#[test]
fn a_partial_row_does_not_ship_the_rest_once_its_column_is_gone() {
    for migration in [
        "ALTER TABLE items DROP COLUMN title;",
        "ALTER TABLE items RENAME COLUMN title TO title_no_sync;",
    ] {
        let sender = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
        sender
            .write(|tx| {
                tx.execute(
                    "INSERT INTO items (id, title, body) VALUES ('r1', 't', 'b')",
                    &[],
                )
            })
            .unwrap();
        let sent = sender
            .scan_table_for_local_changes("items", None, ScanFilters::default())
            .unwrap();
        let (title, body): (Vec<_>, Vec<_>) =
            sent.into_iter().partition(|c| c.column_name == "title");
        let fx = Fixture::with_source(source(&[ITEMS]));
        let db = Database::open(fx.config.clone()).unwrap();
        db.apply_remote_changes(title).unwrap();
        drop(db);

        let db = Database::open(DatabaseConfig {
            migration_source: source(&[ITEMS, ("0002_change", migration)]),
            ..fx.config.clone()
        })
        .unwrap();

        assert_eq!(shipped(&db), [], "{migration}");
        // The rest still arrives, and ships with its own clock.
        let clock = body[0].hlc_timestamp.clone();
        db.apply_remote_changes(body).unwrap();
        assert_eq!(shipped(&db), [("body".to_string(), clock)], "{migration}");
    }
}
