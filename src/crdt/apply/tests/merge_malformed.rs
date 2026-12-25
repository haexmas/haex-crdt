//! A merge's delete whose `merged_into` names no whole key is a malformed
//! delete-log entry: it must not fail the batch.

use serde_json::json;

use super::{change, make_fixture, resign};
use crate::crdt::apply::{apply_remote_changes, SignatureApplyPolicy};
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
    MERGED_INTO_COLUMN,
};
use crate::signature::TestSigner;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";

#[test]
fn a_partial_merged_into_key_does_not_fail_the_batch() {
    let (mut conn, hlc, _dev) = make_fixture();
    conn.execute_batch(&format!(
        "CREATE TABLE pairs (
             a TEXT NOT NULL, b TEXT NOT NULL, note TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             PRIMARY KEY (a, b)
         );
         INSERT INTO pairs (a, b, note, {HLC_TIMESTAMP_COLUMN})
         VALUES ('x', '1', 'merged', '{HLC1}'), ('z', '1', 'other', '{HLC1}');"
    ))
    .unwrap();
    let entry = [
        ("table_name", json!("pairs")),
        ("row_pks", json!(r#"{"a":"x","b":"1"}"#)),
        (MERGED_INTO_COLUMN, json!(r#"{"a":"z"}"#)),
    ]
    .into_iter()
    .map(|(column, value)| resign(change(DELETED_ROWS_TABLE, "d1", column, HLC2, value)))
    .collect();

    let result = apply_remote_changes(
        &mut conn,
        entry,
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    );

    assert!(result.is_ok(), "{result:?}");
    let note: String = conn
        .query_row("SELECT note FROM pairs WHERE a = 'z'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(note, "other");
}
