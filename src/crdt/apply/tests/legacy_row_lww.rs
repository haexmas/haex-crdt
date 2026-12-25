//! A row with no column HLCs carries its row HLC for every column, as the
//! scanner ships it.

use rusqlite::Connection;
use serde_json::{json, Map, Value as JsonValue};

use super::{change, make_fixture};
use crate::crdt::apply::{apply_remote_changes, ApplyOutcome, SignatureApplyPolicy};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::signature::TestSigner;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";
const HLC3: &str = "0000000000000003/abcdef0000000000000000000000";

/// Applies `body` at `hlc` to a row written at `HLC2` without column HLCs.
fn apply_to_legacy_row(hlc_of_change: &str) -> (Connection, ApplyOutcome) {
    let (mut conn, hlc, _dev) = make_fixture();
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL, body TEXT, note TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT,
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );
         INSERT INTO items (id, body, note, {HLC_TIMESTAMP_COLUMN})
         VALUES ('r1', 'kept', 'side', '{HLC2}');"
    ))
    .unwrap();
    let outcome = apply_remote_changes(
        &mut conn,
        vec![change("items", "r1", "body", hlc_of_change, json!("sent"))],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();
    (conn, outcome)
}

#[test]
fn a_change_older_than_a_row_without_column_hlcs_is_stale() {
    let (conn, outcome) = apply_to_legacy_row(HLC1);

    let body: String = conn
        .query_row("SELECT body FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(body, "kept");
    assert_eq!(outcome.report.skipped_stale, 1);
}

#[test]
fn a_newer_change_keeps_the_row_hlc_of_the_other_columns() {
    let (conn, _) = apply_to_legacy_row(HLC3);

    let map: String = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN} FROM items"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    let map: Map<String, JsonValue> = serde_json::from_str(&map).unwrap();
    assert_eq!(map.get("body"), Some(&json!(HLC3)));
    assert_eq!(map.get("note"), Some(&json!(HLC2)), "still shipped");
}
