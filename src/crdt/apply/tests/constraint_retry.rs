//! A write refused by a UNIQUE constraint is retried after the rest of its
//! phase, so a value released by a later row of the same batch is taken.
//! A conflict nothing in the batch resolves is still reported, once.

use rusqlite::Connection;
use serde_json::json;

use super::{change, create_crdt_table, make_fixture};
use crate::crdt::apply::{apply_remote_changes, ConstraintKind, SignatureApplyPolicy};
use crate::crdt::hold::HeldReason;
use crate::signature::TestSigner;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";
const HLC3: &str = "0000000000000003/abcdef0000000000000000000000";

fn names(conn: &Connection) -> Vec<(String, Option<String>)> {
    conn.prepare("SELECT id, name FROM people ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn store_with_a_and_b() -> (Connection, crate::crdt::hlc::HlcService) {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "people", "name TEXT UNIQUE");
    apply_remote_changes(
        &mut conn,
        vec![
            change("people", "a", "name", HLC1, json!("x")),
            change("people", "b", "name", HLC1, json!("y")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();
    (conn, hlc)
}

#[test]
fn a_value_a_later_row_releases_is_taken_by_an_update() {
    let (mut conn, hlc) = store_with_a_and_b();
    // The peer moved b from y to w and gave a the name y; only the latest
    // change of each row arrives, and a's comes first.
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("people", "a", "name", HLC2, json!("y")),
            change("people", "b", "name", HLC3, json!("w")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 2);
    assert_eq!(outcome.report.skipped_constraint, 0);
    assert!(outcome.skipped.is_empty());
    assert_eq!(
        names(&conn),
        [
            ("a".to_string(), Some("y".to_string())),
            ("b".to_string(), Some("w".to_string()))
        ]
    );
}

#[test]
fn a_value_a_later_row_releases_is_taken_by_an_insert() {
    let (mut conn, hlc) = store_with_a_and_b();
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("people", "c", "name", HLC2, json!("x")),
            change("people", "a", "name", HLC3, json!("z")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 2);
    assert!(outcome.skipped.is_empty());
    assert_eq!(names(&conn).len(), 3);
}

#[test]
fn a_conflict_nothing_in_the_batch_resolves_holds_both_groups() {
    let (mut conn, hlc) = store_with_a_and_b();
    // A swap needs both values free at once; neither write can land.
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("people", "a", "name", HLC2, json!("y")),
            change("people", "b", "name", HLC3, json!("x")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 0);
    assert_eq!(outcome.report.held, 2);
    assert!(outcome.skipped.is_empty());
    let unique = HeldReason::Constraint {
        table: "people".into(),
        kind: ConstraintKind::Unique,
    };
    assert!(outcome.groups.held.iter().all(|g| g.reason == unique));
    assert_eq!(outcome.groups.held.len(), 2);
    assert_eq!(
        names(&conn),
        [
            ("a".to_string(), Some("x".to_string())),
            ("b".to_string(), Some("y".to_string()))
        ]
    );
}
