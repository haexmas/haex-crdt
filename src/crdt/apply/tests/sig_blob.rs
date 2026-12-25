//! A signature covers the SQLite type of what it signs: a signed text cannot
//! be rewritten into the BLOB its characters encode (spec 003, US2-2).

use rusqlite::Connection;
use serde_json::json;

use super::{change, create_crdt_table, make_fixture, resign};
use crate::crdt::apply::{apply_remote_changes, SignatureApplyPolicy};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::ColumnChange;
use crate::TestSigner;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";

fn apply(conn: &mut Connection, hlc: &crate::crdt::hlc::HlcService, change: ColumnChange) {
    // A refusal may be reported as an error or in the outcome; the rows tell.
    let _ = apply_remote_changes(
        conn,
        vec![change],
        hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    );
}

fn strings(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

#[test]
fn a_signed_text_value_replayed_as_a_blob_is_refused() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let signed = change("items", "r1", "body", HLC1, json!("abcd"));
    apply(&mut conn, &hlc, signed.clone());

    // "abcd" is the base64 text of the bytes 69 b7 1d.
    let forged = ColumnChange {
        value: json!({"$blob_hex": "69b71d"}),
        ..signed
    };
    apply(&mut conn, &hlc, forged);

    assert_eq!(
        strings(
            &conn,
            "SELECT typeof(body) || ':' || quote(body) FROM items"
        ),
        ["text:'abcd'"]
    );
}

#[test]
fn a_signed_text_key_replayed_as_a_blob_key_creates_no_row() {
    let (mut conn, hlc, _dev) = make_fixture();
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL,
             body TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .unwrap();
    let signed = resign(change("items", "abcd", "body", HLC1, json!("value")));
    apply(&mut conn, &hlc, signed.clone());

    let forged = ColumnChange {
        row_pks: r#"{"id":{"$blob_hex":"69b71d"}}"#.to_string(),
        ..signed
    };
    apply(&mut conn, &hlc, forged);

    assert_eq!(
        strings(&conn, "SELECT typeof(id) || ':' || quote(id) FROM items"),
        ["text:'abcd'"]
    );
}
