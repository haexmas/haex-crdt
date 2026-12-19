//! Rows that collide on a merge index merge whatever their claims' HLCs
//! (the key decides, spec 011 research R3). A received merge record moves
//! the merged row into its survivor, each moved cell keeping its HLC and
//! signed by this store; a policy without a local signer holds it.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::{json, Map, Value as JsonValue};

use super::unique_signer::WithoutLocalSigner;
use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture, resign};
use crate::crdt::apply::{
    apply_remote_changes, column_sig_preimage_from_parts, ConstraintKind, SignatureApplyPolicy,
};
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, CONFLICTS_TABLE, MERGED_ROWS_TABLE,
};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::HeldReason;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::ColumnChange;
use crate::signature::{SignatureProvider, TestSigner, Verdict};

fn peer_hlc(hlc: &HlcService, minutes: u64) -> String {
    let own = hlc_ahead_of_now(hlc, Duration::from_secs(minutes * 60));
    let (time, _) = own.split_once('/').unwrap();
    format!("{time}/abcdef0000000000000000000000")
}

fn items(conn: &Connection) {
    create_crdt_table(conn, "items", "email TEXT NOT NULL, name TEXT");
    conn.execute_batch("CREATE UNIQUE INDEX items_email_merge ON items (email)")
        .unwrap();
}

/// `(id, email, name)` of every row.
fn rows(conn: &Connection) -> Vec<(String, String, Option<String>)> {
    let mut stmt = conn
        .prepare("SELECT id, email, name FROM items ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// A merge record of `items`: row `merged` merged into row `survivor`.
fn record(merged: &str, survivor: &str, hlc: &str) -> ColumnChange {
    let merged = json!(format!(r#"{{"id":"{merged}"}}"#));
    resign(ColumnChange {
        table_name: MERGED_ROWS_TABLE.to_string(),
        row_pks: row_key_json([("table_name", &json!("items")), ("merged_pks", &merged)]).unwrap(),
        column_name: "survivor_pks".to_string(),
        hlc_timestamp: hlc.to_string(),
        value: json!(format!(r#"{{"id":"{survivor}"}}"#)),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })
}

#[test]
fn claims_with_equal_hlcs_merge_into_the_smaller_key() {
    let (mut conn, hlc, _) = make_fixture();
    items(&conn);
    let signer = TestSigner::new("local");
    let mut policy = SignatureApplyPolicy::new(&signer);
    let claim = peer_hlc(&hlc, 1);
    apply_remote_changes(
        &mut conn,
        vec![change("items", "b", "email", &claim, json!("x"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    let outcome = apply_remote_changes(
        &mut conn,
        vec![change("items", "a", "email", &claim, json!("x"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    assert_eq!(outcome.report.merged, 1);
    assert_eq!(outcome.report.held, 0, "{outcome:?}");
    assert_eq!(rows(&conn), [("a".into(), "x".into(), None)]);
    assert_eq!(count(&conn, CONFLICTS_TABLE), 0);
    let survivor: String = conn
        .query_row(
            &format!("SELECT survivor_pks FROM {MERGED_ROWS_TABLE}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(survivor, r#"{"id":"a"}"#);
}

/// A store holding `a` and `b` with distinct emails; `b`'s name is newer.
fn two_rows(conn: &mut Connection, hlc: &HlcService) -> String {
    items(conn);
    let (older, newer) = (peer_hlc(hlc, 1), peer_hlc(hlc, 2));
    let signer = TestSigner::new("local");
    apply_remote_changes(
        conn,
        vec![
            change("items", "a", "email", &older, json!("x")),
            change("items", "a", "name", &older, json!("Ann")),
            change("items", "b", "email", &newer, json!("y")),
            change("items", "b", "name", &newer, json!("Bob")),
        ],
        hlc,
        &mut SignatureApplyPolicy::new(&signer),
    )
    .unwrap();
    newer
}

#[test]
fn a_received_merge_record_moves_newer_cells_keeping_their_hlc_signed_by_this_store() {
    let (mut conn, hlc, _) = make_fixture();
    let newer = two_rows(&mut conn, &hlc);
    let signer = TestSigner::new("local");

    let outcome = apply_remote_changes(
        &mut conn,
        vec![record("b", "a", &peer_hlc(&hlc, 3))],
        &hlc,
        &mut SignatureApplyPolicy::new(&signer),
    )
    .unwrap();

    assert_eq!(outcome.report.held, 0, "{outcome:?}");
    assert_eq!(outcome.report.merged, 0, "this store merged nothing itself");
    assert_eq!(rows(&conn), [("a".into(), "y".into(), Some("Bob".into()))]);
    let (hlcs, sigs): (String, String) = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN}, {COLUMN_SIGS_COLUMN} FROM items"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let hlcs: Map<String, JsonValue> = serde_json::from_str(&hlcs).unwrap();
    let sigs: Map<String, JsonValue> = serde_json::from_str(&sigs).unwrap();
    assert_eq!(hlcs["name"], json!(newer), "the moved cell keeps its HLC");
    let preimage =
        column_sig_preimage_from_parts("items", r#"{"id":"a"}"#, "name", &newer, &json!("Bob"));
    assert_eq!(
        signer.verify_column(&preimage, &sigs["name"]),
        Verdict::Valid
    );
}

#[test]
fn a_policy_without_a_local_signer_holds_a_received_merge_record() {
    let (mut conn, hlc, _) = make_fixture();
    two_rows(&mut conn, &hlc);
    let signer = TestSigner::new("local");
    let mut policy = WithoutLocalSigner(SignatureApplyPolicy::new(&signer));

    let outcome = apply_remote_changes(
        &mut conn,
        vec![record("b", "a", &peer_hlc(&hlc, 3))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    assert_eq!(outcome.report.held, 1);
    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::Constraint {
            table: MERGED_ROWS_TABLE.into(),
            kind: ConstraintKind::Unique,
        }
    );
    assert_eq!(rows(&conn).len(), 2, "nothing merged");
    assert_eq!(count(&conn, MERGED_ROWS_TABLE), 0);
}
