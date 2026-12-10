//! A rename is not a new write (spec 007, US2): two stores that run the
//! same rename list nothing because of it, and a real edit still wins by
//! its own time.

use rusqlite::params;

use super::super::*;
use super::renamed_columns::{schema, shipped, store};

const RENAME: &str = "ALTER TABLE items RENAME COLUMN tag TO label";

fn exchange(a: &Database, b: &Database) {
    b.apply_remote_changes(shipped(a, "items")).unwrap();
    a.apply_remote_changes(shipped(b, "items")).unwrap();
}

/// The newest HLC `db` lists: what a peer that took everything has seen.
fn progress(db: &Database) -> String {
    shipped(db, "items")
        .into_iter()
        .map(|c| c.hlc_timestamp)
        .max()
        .unwrap()
}

fn rows(db: &Database) -> Vec<(String, Option<String>, Option<String>)> {
    db.with_locked_conn(|conn| {
        let mut stmt = conn
            .prepare("SELECT id, body, label FROM items ORDER BY id")
            .map_err(crate::Error::from)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(crate::Error::from)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(crate::Error::from)?;
        Ok(rows)
    })
    .unwrap()
}

fn set_tag(db: &Database, id: &str, tag: &str) {
    db.write(|tx| tx.execute("UPDATE items SET tag = ?1 WHERE id = ?2", params![tag, id]))
        .unwrap();
}

#[test]
fn two_stores_that_run_the_same_rename_send_nothing_because_of_it() {
    let a = store(3);
    let b = store(0);
    exchange(&a, &b);
    let (seen_by_a, seen_by_b) = (progress(&a), progress(&b));

    schema(&a, &[RENAME]).unwrap();
    schema(&b, &[RENAME]).unwrap();

    let since = |db: &Database, after: &str| {
        db.scan_table_for_local_changes("items", Some(after), ScanFilters::default())
            .unwrap()
    };
    assert!(since(&a, &seen_by_a).is_empty(), "A lists nothing new");
    assert!(since(&b, &seen_by_b).is_empty(), "B lists nothing new");

    let before = rows(&a);
    exchange(&a, &b);
    assert_eq!(rows(&a), before);
    assert_eq!(rows(&b), before);
}

#[test]
fn the_newer_edit_wins_across_a_rename_both_stores_ran() {
    let a = store(1);
    let b = store(0);
    exchange(&a, &b);
    set_tag(&b, "r0", "from b");
    set_tag(&a, "r0", "from a");

    schema(&a, &[RENAME]).unwrap();
    schema(&b, &[RENAME]).unwrap();
    exchange(&a, &b);

    for db in [&a, &b] {
        assert_eq!(rows(db)[0].2.as_deref(), Some("from a"));
    }
}
