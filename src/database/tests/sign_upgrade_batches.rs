//! The upgrade pass signs a table in batches along its primary key, each
//! batch committed with the key of its last row; an interrupted pass
//! resumes after the last batch it committed (spec 003, FR-014).

use super::super::sign_upgrade::{FAIL_BEFORE_BATCH, TEST_BATCH_ROWS};
use super::super::*;
use super::resend_support::verifies;
use super::sign_upgrade::{downgrade, raw};
use super::{source, Fixture};
use crate::table_names::TABLE_CRDT_CONFIGS;

const LOOSE: (&str, &str) = (
    "0001_loose",
    "CREATE TABLE loose (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

/// Sets the test hooks of the pass for its lifetime.
struct Hooks;

impl Hooks {
    fn set(rows: usize, fail_before_batch: Option<usize>) -> Self {
        TEST_BATCH_ROWS.with(|n| n.set(Some(rows)));
        FAIL_BEFORE_BATCH.with(|n| n.set(fail_before_batch));
        Hooks
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        TEST_BATCH_ROWS.with(|n| n.set(None));
        FAIL_BEFORE_BATCH.with(|n| n.set(None));
    }
}

/// A closed store whose only unsigned table is `loose`, holding `ids`.
fn unsigned_loose(ids: &[&str]) -> Fixture {
    let inserts: Vec<String> = ids
        .iter()
        .map(|id| format!("INSERT INTO loose (id, title) VALUES ('{id}', 't')"))
        .collect();
    unsigned(LOOSE, "loose", &inserts)
}

/// A closed store made by `migration` and `inserts`, whose only unsigned
/// table is `table`.
fn unsigned(migration: (&str, &str), table: &str, inserts: &[String]) -> Fixture {
    let fx = Fixture::with_source(source(&[migration]));
    let db = Database::open(fx.config.clone()).unwrap();
    for insert in inserts {
        db.write(|tx| tx.execute(insert, &[])).unwrap();
    }
    drop(db);
    downgrade(&fx, &[table]);
    // Every other synced table counts as signed, so batches count `table`.
    let conn = raw(&fx);
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) \
             SELECT 'signatures_upgrade_table:' || name, 'system', 'done' \
             FROM sqlite_master WHERE type = 'table' AND name <> ?1"
        ),
        [table],
    )
    .unwrap();
    fx
}

/// The `title` signature of each row of `loose`, by key.
fn signatures(fx: &Fixture) -> Vec<(String, Option<String>)> {
    let conn = raw(fx);
    let mut stmt = conn
        .prepare(
            "SELECT id, json_extract(haex_column_sigs_no_sync, '$.title') \
             FROM loose ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

fn position(fx: &Fixture) -> Option<String> {
    position_of(fx, "loose")
}

fn position_of(fx: &Fixture, table: &str) -> Option<String> {
    raw(fx)
        .query_row(
            &format!(
                "SELECT value FROM {TABLE_CRDT_CONFIGS} \
                 WHERE key = 'signatures_upgrade_table:' || ?1"
            ),
            [table],
            |r| r.get(0),
        )
        .ok()
}

#[test]
fn an_interrupted_table_resumes_after_its_last_committed_batch() {
    let fx = unsigned_loose(&["a", "b", "c", "d", "e", "f", "g"]);

    let failed = {
        let _hooks = Hooks::set(3, Some(2));
        Database::open(fx.config.clone())
    };

    assert!(failed.is_err(), "the open must fail with the pass");
    assert_eq!(position(&fx).as_deref(), Some(r#"["f"]"#));
    let signed: Vec<bool> = signatures(&fx).iter().map(|(_, s)| s.is_some()).collect();
    assert_eq!(signed, [true, true, true, true, true, true, false]);

    // A row the resumed pass signed again would lose this marker.
    raw(&fx)
        .execute(
            "UPDATE loose SET haex_column_sigs_no_sync = '{\"title\":\"kept\"}' \
             WHERE id = 'a'",
            [],
        )
        .unwrap();
    let db = {
        let _hooks = Hooks::set(3, None);
        Database::open(fx.config.clone()).unwrap()
    };
    drop(db);

    let after = signatures(&fx);
    assert_eq!(after[0].1.as_deref(), Some("kept"), "`a` was signed again");
    assert!(after.iter().all(|(_, s)| s.is_some()), "{after:?}");
    assert_eq!(position(&fx), None, "the record of tables goes");
}

#[test]
fn a_table_that_fills_its_last_batch_exactly_ends() {
    let fx = unsigned_loose(&["a", "b", "c", "d"]);

    let db = {
        let _hooks = Hooks::set(2, None);
        Database::open(fx.config.clone()).unwrap()
    };
    drop(db);

    assert!(signatures(&fx).iter().all(|(_, s)| s.is_some()));
}

#[test]
fn a_key_in_another_order_than_its_columns_is_signed_as_the_scan_ships_it() {
    let pairs = (
        "0001_pairs",
        "CREATE TABLE pairs (a TEXT NOT NULL, b INTEGER NOT NULL, title TEXT, \
         PRIMARY KEY (b, a));",
    );
    let inserts: Vec<String> = [(2, "x"), (1, "y"), (1, "x"), (3, "a")]
        .iter()
        .map(|(b, a)| format!("INSERT INTO pairs (a, b, title) VALUES ('{a}', {b}, 't')"))
        .collect();
    let fx = unsigned(pairs, "pairs", &inserts);

    let db = {
        let _hooks = Hooks::set(2, None);
        Database::open(fx.config.clone()).unwrap()
    };

    let shipped = db
        .scan_table_for_local_changes("pairs", None, ScanFilters::default())
        .unwrap();
    assert!(!shipped.is_empty());
    assert!(shipped.iter().all(verifies), "{shipped:?}");
}
