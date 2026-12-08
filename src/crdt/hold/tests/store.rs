//! The held-groups store (T010).

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

use crate::crdt::apply::ConstraintKind;
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::hold::store::{self, NewHeld};
use crate::crdt::hold::HeldReason;
use crate::crdt::scanner::ColumnChange;
use crate::db::migrations::run_migrations;
use crate::migration::StaticMigrationSource;
use crate::table_names::TABLE_HELD_ROWS;

fn store_conn() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &StaticMigrationSource(Default::default())).unwrap();
    conn
}

fn change(table: &str, id: &str, column: &str, hlc: &str) -> ColumnChange {
    ColumnChange {
        table_name: table.into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: column.into(),
        hlc_timestamp: hlc.into(),
        value: json!("v"),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    }
}

fn hold(
    conn: &Connection,
    origin: Uuid,
    hlc: &str,
    scope: Option<&str>,
    changes: &[ColumnChange],
) -> i64 {
    store::put(
        conn,
        &NewHeld {
            origin,
            hlc,
            scope,
            reason: &HeldReason::IncompleteRow {
                table: "items".into(),
            },
            changes,
        },
        false,
        false,
    )
    .unwrap()
}

fn key(table: &str, id: &str) -> (String, String) {
    (table.to_string(), format!(r#"{{"id":"{id}"}}"#))
}

#[test]
fn a_held_group_is_found_by_origin_and_hlc_and_by_a_row_it_writes() {
    let conn = store_conn();
    let origin = Uuid::new_v4();
    let changes = vec![
        change("items", "a", "body", "5/1"),
        change("items", "b", "body", "5/1"),
    ];
    hold(&conn, origin, "5/1", None, &changes);

    let found = store::find(&conn, origin, "5/1").unwrap().unwrap();
    assert_eq!(found.changes, changes);
    assert_eq!(found.origin, origin);
    assert!(store::find(&conn, origin, "6/1").unwrap().is_none());

    let by_row = store::by_rows(&conn, &BTreeSet::from([key("items", "b")])).unwrap();
    assert_eq!(by_row.len(), 1);
    assert!(store::by_rows(&conn, &BTreeSet::from([key("items", "c")]))
        .unwrap()
        .is_empty());
}

#[test]
fn holding_the_same_group_twice_keeps_one() {
    let conn = store_conn();
    let origin = Uuid::new_v4();
    let changes = vec![change("items", "a", "body", "5/1")];
    let first = hold(&conn, origin, "5/1", None, &changes);
    let second = hold(&conn, origin, "5/1", None, &changes);

    assert_eq!(first, second);
    assert_eq!(store::all(&conn).unwrap().len(), 1);
}

#[test]
fn a_fresh_copy_replaces_the_changes_and_clears_the_mark() {
    let conn = store_conn();
    let origin = Uuid::new_v4();
    let reason = HeldReason::Refetch;
    let old = vec![change("items", "a", "old_name", "5/1")];
    let new = vec![change("items", "a", "new_name", "5/1")];
    let held = |changes: &[ColumnChange], refetch| {
        store::put(
            &conn,
            &NewHeld {
                origin,
                hlc: "5/1",
                scope: None,
                reason: &reason,
                changes,
            },
            refetch,
            false,
        )
        .unwrap()
    };
    held(&old, true);
    assert!(store::find(&conn, origin, "5/1").unwrap().unwrap().refetch);

    held(&new, false);
    let found = store::find(&conn, origin, "5/1").unwrap().unwrap();
    assert_eq!(found.changes, new);
    assert!(!found.refetch);
}

#[test]
fn deleting_a_group_deletes_its_rows() {
    let conn = store_conn();
    let id = hold(
        &conn,
        Uuid::new_v4(),
        "5/1",
        None,
        &[change("items", "a", "body", "5/1")],
    );

    store::delete(&conn, id).unwrap();

    assert!(store::all(&conn).unwrap().is_empty());
    let rows: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_HELD_ROWS}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn groups_load_by_reason_and_in_scope_and_hlc_order() {
    let conn = store_conn();
    let origin = Uuid::new_v4();
    hold(
        &conn,
        origin,
        "20/1",
        Some("b"),
        &[change("items", "a", "x", "20/1")],
    );
    hold(
        &conn,
        origin,
        "9/1",
        Some("b"),
        &[change("items", "b", "x", "9/1")],
    );
    hold(
        &conn,
        origin,
        "30/1",
        Some("a"),
        &[change("items", "c", "x", "30/1")],
    );
    store::put(
        &conn,
        &NewHeld {
            origin,
            hlc: "40/1",
            scope: None,
            reason: &HeldReason::Constraint {
                table: "items".into(),
                kind: ConstraintKind::Unique,
            },
            changes: &[change("items", "d", "x", "40/1")],
        },
        false,
        false,
    )
    .unwrap();

    let order: Vec<String> = store::all(&conn)
        .unwrap()
        .into_iter()
        .map(|g| g.hlc)
        .collect();
    assert_eq!(
        order,
        ["40/1", "30/1", "9/1", "20/1"],
        "unscoped first, then scope by scope in HLC order"
    );

    let unique = store::by_reasons(&conn, &["unique"]).unwrap();
    assert_eq!(unique.len(), 1);
    assert_eq!(unique[0].hlc, "40/1");
}

#[test]
fn bytes_are_summed_per_scope() {
    let conn = store_conn();
    let origin = Uuid::new_v4();
    hold(
        &conn,
        origin,
        "1/1",
        Some("s"),
        &[change("items", "a", "x", "1/1")],
    );
    hold(
        &conn,
        origin,
        "2/1",
        Some("s"),
        &[change("items", "b", "x", "2/1")],
    );
    hold(
        &conn,
        origin,
        "3/1",
        None,
        &[change("items", "c", "x", "3/1")],
    );

    let one = store::find(&conn, origin, "1/1").unwrap().unwrap().bytes;
    assert!(one > 0);
    assert_eq!(store::bytes_in(&conn, Some("s")).unwrap(), 2 * one);
    assert_eq!(store::bytes_in(&conn, None).unwrap(), one);
    assert_eq!(store::bytes_in(&conn, Some("other")).unwrap(), 0);
}

#[test]
fn a_delete_log_entry_is_found_by_the_row_it_deletes() {
    let conn = store_conn();
    let log = |column: &str, value: serde_json::Value| ColumnChange {
        value,
        ..change(DELETED_ROWS_TABLE, "del-1", column, "7/1")
    };
    let changes = vec![
        log("table_name", json!("items")),
        log("row_pks", json!(r#"{"id":"a"}"#)),
    ];
    hold(&conn, Uuid::new_v4(), "7/1", None, &changes);

    assert_eq!(
        store::by_rows(&conn, &BTreeSet::from([key("items", "a")]))
            .unwrap()
            .len(),
        1
    );
}
