//! The resend queue's store: one entry per column, read in delivery-HLC
//! order, removed per row and pruned by cutoff (spec 003, R9, FR-021).

use rusqlite::Connection;

use super::*;
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;

fn queue_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../../db/migrations/sql/0005_resend.sql"))
        .unwrap();
    conn.execute_batch(include_str!(
        "../../db/migrations/sql/0006_resend_kept_against.sql"
    ))
    .unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE {TABLE_CRDT_DIRTY_TABLES} (
             table_name TEXT PRIMARY KEY NOT NULL,
             last_modified TEXT
         );"
    ))
    .unwrap();
    conn
}

/// Queues a column with no delete it was kept against: an entry queued
/// already keeps its delivery HLC.
fn queue(
    conn: &Connection,
    table: &str,
    row_key: &str,
    column: &str,
    delivered_at: &str,
) -> Result<bool, crate::db::error::DatabaseError> {
    queue_kept_against(conn, table, row_key, column, delivered_at, None)
}

fn hlc(time: u64, node: &str) -> String {
    format!("{time}/{node}")
}

fn columns(entries: &[Entry]) -> Vec<(&str, &str)> {
    entries
        .iter()
        .map(|e| (e.row_key.as_str(), e.column.as_str()))
        .collect()
}

#[test]
fn a_column_queued_again_keeps_its_first_delivery_hlc() {
    let conn = queue_db();
    let row = r#"{"id":"r1"}"#;
    assert!(queue(&conn, "notes", row, "body", &hlc(10, "a")).unwrap());
    assert!(!queue(&conn, "notes", row, "body", &hlc(20, "a")).unwrap());

    let due = due(&conn, "notes", None).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].delivered_at, hlc(10, "a"));
}

#[test]
fn a_local_write_refreshes_delivery_without_losing_delete_replay_state() {
    let conn = queue_db();
    let row = r#"{"id":"r1"}"#;
    queue_kept_against(
        &conn,
        "notes",
        row,
        "body",
        &hlc(10, "a"),
        Some(&hlc(5, "b")),
    )
    .unwrap();

    assert!(queue_local_write(&conn, "notes", row, "body", &hlc(30, "a")).unwrap());

    let due = due(&conn, "notes", Some(&hlc(20, "a"))).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].delivered_at, hlc(30, "a"));
    assert!(!queue_kept_against(
        &conn,
        "notes",
        row,
        "body",
        &hlc(40, "a"),
        Some(&hlc(5, "b")),
    )
    .unwrap());
}

#[test]
fn queueing_marks_the_table_dirty() {
    let conn = queue_db();
    queue(&conn, "notes", r#"{"id":"r1"}"#, "body", &hlc(10, "a")).unwrap();

    let dirty: Vec<String> = conn
        .prepare(&format!("SELECT table_name FROM {TABLE_CRDT_DIRTY_TABLES}"))
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(dirty, vec!["notes".to_string()]);
}

#[test]
fn due_entries_come_in_delivery_order_after_the_cursor() {
    let conn = queue_db();
    queue(&conn, "notes", r#"{"id":"r1"}"#, "body", &hlc(30, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"r2"}"#, "body", &hlc(9, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"r3"}"#, "body", &hlc(10, "b")).unwrap();
    queue(&conn, "notes", r#"{"id":"r4"}"#, "body", &hlc(10, "a")).unwrap();
    queue(&conn, "other", r#"{"id":"r5"}"#, "body", &hlc(40, "a")).unwrap();

    let all = due(&conn, "notes", None).unwrap();
    assert_eq!(
        columns(&all),
        vec![
            (r#"{"id":"r2"}"#, "body"),
            (r#"{"id":"r4"}"#, "body"),
            (r#"{"id":"r3"}"#, "body"),
            (r#"{"id":"r1"}"#, "body"),
        ]
    );

    // The cursor is exclusive and compares time, then node.
    let after = due(&conn, "notes", Some(&hlc(10, "a"))).unwrap();
    assert_eq!(
        columns(&after),
        vec![(r#"{"id":"r3"}"#, "body"), (r#"{"id":"r1"}"#, "body")]
    );
}

#[test]
fn removing_a_row_drops_only_its_entries() {
    let conn = queue_db();
    queue(&conn, "notes", r#"{"id":"r1"}"#, "a", &hlc(10, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"r1"}"#, "b", &hlc(10, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"r2"}"#, "a", &hlc(10, "a")).unwrap();
    queue(&conn, "other", r#"{"id":"r1"}"#, "a", &hlc(10, "a")).unwrap();

    assert_eq!(remove_row(&conn, "notes", r#"{"id":"r1"}"#).unwrap(), 2);

    assert_eq!(
        columns(&due(&conn, "notes", None).unwrap()),
        vec![(r#"{"id":"r2"}"#, "a")]
    );
    assert_eq!(due(&conn, "other", None).unwrap().len(), 1);
}

#[test]
fn prune_drops_entries_below_the_cutoff_or_all_of_them() {
    let conn = queue_db();
    queue(&conn, "notes", r#"{"id":"old"}"#, "a", &hlc(99, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"edge"}"#, "a", &hlc(100, "a")).unwrap();
    queue(&conn, "notes", r#"{"id":"new"}"#, "a", &hlc(1000, "a")).unwrap();

    assert_eq!(prune(&conn, Some(100)).unwrap(), 1);
    assert_eq!(
        columns(&due(&conn, "notes", None).unwrap()),
        vec![(r#"{"id":"edge"}"#, "a"), (r#"{"id":"new"}"#, "a")]
    );

    assert_eq!(prune(&conn, None).unwrap(), 2);
    assert!(due(&conn, "notes", None).unwrap().is_empty());
}

#[test]
fn a_replayed_or_older_delete_keeps_the_delivery_hlc() {
    let conn = queue_db();
    let row = r#"{"id":"r1"}"#;
    let kept = |delivered: u64, delete: &str| {
        queue_kept_against(
            &conn,
            "notes",
            row,
            "body",
            &hlc(delivered, "a"),
            Some(delete),
        )
        .unwrap()
    };
    assert!(kept(10, &hlc(5, "b")));

    assert!(!kept(20, &hlc(5, "b")), "the same delete");
    assert!(!kept(30, &hlc(4, "c")), "an older delete");

    assert_eq!(
        due(&conn, "notes", None).unwrap()[0].delivered_at,
        hlc(10, "a")
    );
}

#[test]
fn a_newer_delete_moves_the_column_to_the_new_delivery_hlc() {
    let conn = queue_db();
    let row = r#"{"id":"r1"}"#;
    let kept = |delivered: u64, delete: &str| {
        queue_kept_against(
            &conn,
            "notes",
            row,
            "body",
            &hlc(delivered, "a"),
            Some(delete),
        )
        .unwrap()
    };
    kept(10, &hlc(5, "b"));
    conn.execute(&format!("DELETE FROM {TABLE_CRDT_DIRTY_TABLES}"), [])
        .unwrap();

    assert!(kept(20, &hlc(15, "b")));

    let due = due(&conn, "notes", None).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].delivered_at, hlc(20, "a"));
    let dirty: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dirty, 1, "the scanner must find the moved entry");
}

#[test]
fn the_first_delete_moves_a_column_the_upgrade_queued() {
    let conn = queue_db();
    let row = r#"{"id":"r1"}"#;
    queue(&conn, "notes", row, "body", &hlc(10, "a")).unwrap();

    let delete = hlc(15, "b");
    assert!(queue_kept_against(&conn, "notes", row, "body", &hlc(20, "a"), Some(&delete)).unwrap());
    // The upgrade, resumed, moves nothing.
    assert!(!queue(&conn, "notes", row, "body", &hlc(30, "a")).unwrap());

    assert_eq!(
        due(&conn, "notes", None).unwrap()[0].delivered_at,
        hlc(20, "a")
    );
}

#[test]
fn entries_without_a_delivery_hlc_get_one_per_row_and_mark_their_table() {
    let mut conn = queue_db();
    conn.execute_batch(&format!(
        "CREATE TABLE {} (key TEXT PRIMARY KEY, type TEXT, value TEXT);",
        crate::table_names::TABLE_CRDT_CONFIGS
    ))
    .unwrap();
    let (r1, r2) = (r#"{"id":"r1"}"#, r#"{"id":"r2"}"#);
    for (row, column) in [(r1, "body"), (r1, "title"), (r2, "body")] {
        queue(&conn, "notes", row, column, "").unwrap();
    }
    queue(&conn, "tags", r1, "label", &hlc(10, "a")).unwrap();
    conn.execute(&format!("DELETE FROM {TABLE_CRDT_DIRTY_TABLES}"), [])
        .unwrap();
    let clock = crate::crdt::hlc::HlcService::new_with_uuid(uuid::Uuid::new_v4());

    assert!(due(&conn, "notes", None).unwrap().is_empty(), "not yet");
    let tx = conn.transaction().unwrap();
    assign_deliveries(&tx, &clock).unwrap();
    let assigned = due(&tx, "notes", None).unwrap();
    assign_deliveries(&tx, &clock).unwrap();
    assert_eq!(due(&tx, "notes", None).unwrap(), assigned, "only once");
    tx.commit().unwrap();

    let of = |row: &str| -> Vec<&str> {
        let entries = assigned.iter().filter(|e| e.row_key == row);
        entries.map(|e| e.delivered_at.as_str()).collect()
    };
    assert_eq!(of(r1).len(), 2);
    assert_eq!(of(r1)[0], of(r1)[1]);
    assert_ne!(of(r1)[0], of(r2)[0]);
    assert!(assigned.iter().all(|e| !e.delivered_at.is_empty()));
    assert_eq!(
        due(&conn, "tags", None).unwrap()[0].delivered_at,
        hlc(10, "a")
    );
    let dirty: Vec<String> = conn
        .prepare(&format!("SELECT table_name FROM {TABLE_CRDT_DIRTY_TABLES}"))
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(dirty, ["notes"]);
}
