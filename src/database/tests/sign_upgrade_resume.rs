//! An upgrade that stops after one table fails the open; the next open
//! finishes the rest and leaves the finished table alone (spec 003, US3-3,
//! FR-014; T040).

use super::super::sign_upgrade::FAIL_BEFORE_TABLE;
use super::super::*;
use super::sign_upgrade::{downgrade, queued, raw, written_by_three_origins, ITEMS, NOTES, TABLES};
use super::{source, Fixture};
use crate::table_names::TABLE_CRDT_CONFIGS;

struct StopBeforeTable;

impl StopBeforeTable {
    fn at(table: usize) -> Self {
        FAIL_BEFORE_TABLE.with(|n| n.set(Some(table)));
        StopBeforeTable
    }
}

impl Drop for StopBeforeTable {
    fn drop(&mut self) {
        FAIL_BEFORE_TABLE.with(|n| n.set(None));
    }
}

fn tables_done(fx: &Fixture) -> Vec<String> {
    let conn = raw(fx);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT substr(key, 26) FROM {TABLE_CRDT_CONFIGS} \
             WHERE key GLOB 'signatures_upgrade_table:*' ORDER BY key"
        ))
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

#[test]
fn an_interrupted_upgrade_resumes_with_the_tables_left() {
    let fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    written_by_three_origins(&fx);
    downgrade(&fx, &TABLES);

    // The empty conflict table comes first; the delete log is the table
    // that finishes with values.
    let failed = {
        let _stop = StopBeforeTable::at(2);
        Database::open(fx.config.clone())
    };

    assert!(failed.is_err(), "the open must fail with the pass");
    let done = tables_done(&fx);
    assert_eq!(done.len(), 2);
    let first: Vec<_> = queued(&raw(&fx))
        .into_iter()
        .filter(|e| e.0 == done[1])
        .collect();
    assert!(!first.is_empty(), "the finished table queued its values");

    let db = Database::open(fx.config.clone()).unwrap();

    drop(db);
    assert!(tables_done(&fx).is_empty(), "the record of tables goes");
    let entries = queued(&raw(&fx));
    let again: Vec<_> = entries.iter().filter(|e| e.0 == done[1]).cloned().collect();
    assert_eq!(again, first, "the finished table was signed again");
    assert!(entries.iter().any(|e| e.0 == "items"));
    assert!(entries.iter().any(|e| e.0 == "notes"));
}
