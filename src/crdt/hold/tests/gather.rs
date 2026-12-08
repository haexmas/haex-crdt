//! The candidates of one call: one per transaction group, in HLC order,
//! with each change's batch index.

use rusqlite::Connection;
use serde_json::json;

use crate::crdt::hold::classify::{gather, Retry};
use crate::crdt::hold::HoldOptions;
use crate::crdt::scanner::ColumnChange;
use crate::db::migrations::run_migrations;
use crate::migration::StaticMigrationSource;

const HLC1: &str = "0000000000000001/abcdef";
const HLC2: &str = "0000000000000002/abcdef";
const HLC3: &str = "0000000000000003/abcdef";

fn store_conn() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &StaticMigrationSource(Default::default())).unwrap();
    conn
}

fn change(id: &str, hlc: &str) -> ColumnChange {
    ColumnChange {
        table_name: "t".into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: "c".into(),
        hlc_timestamp: hlc.into(),
        value: json!("v"),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    }
}

#[test]
fn changes_with_one_hlc_are_one_candidate_in_batch_order() {
    let conn = store_conn();
    let batch = vec![change("a", HLC1), change("x", HLC2), change("b", HLC1)];
    let candidates = gather(&conn, &batch, Retry::ForBatch, &HoldOptions::default()).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].indices, [0, 2]);
    let rows: Vec<&str> = candidates[0]
        .changes
        .iter()
        .map(|c| c.row_pks.as_str())
        .collect();
    assert_eq!(rows, [r#"{"id":"a"}"#, r#"{"id":"b"}"#]);
    assert!(candidates.iter().all(|c| c.in_batch && c.stored.is_none()));
}

#[test]
fn candidates_come_in_ascending_hlc_order() {
    let conn = store_conn();
    let batch = vec![change("a", HLC3), change("b", HLC1), change("c", HLC2)];
    let candidates = gather(&conn, &batch, Retry::ForBatch, &HoldOptions::default()).unwrap();
    let hlcs: Vec<&str> = candidates.iter().map(|c| c.hlc.as_str()).collect();
    assert_eq!(hlcs, [HLC1, HLC2, HLC3]);
}
