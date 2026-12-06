//! Trigger setup and firing end to end: what the INSERT, UPDATE and DELETE
//! triggers write, and the `triggers_enabled` switch. Split out of
//! `tests.rs` to keep it under the repo's file-size cap.

use super::*;

#[test]
fn setup_returns_table_not_found_when_table_missing() {
    let conn = Connection::open_in_memory().unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    assert!(matches!(
        setup_triggers_for_table(&tx, "no_such_table", false).unwrap(),
        TriggerSetupResult::TableNotFound
    ));
}

#[test]
fn setup_errors_when_hlc_column_missing() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE items (id TEXT PRIMARY KEY)", [])
        .unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    let err = setup_triggers_for_table(&tx, "items", false).unwrap_err();
    assert!(matches!(err, CrdtSetupError::HlcColumnMissing { .. }));
}

#[test]
fn setup_errors_when_primary_key_missing() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE items (
                id TEXT,
                {HLC_TIMESTAMP_COLUMN} TEXT
            )"
        ),
        [],
    )
    .unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    let err = setup_triggers_for_table(&tx, "items", false).unwrap_err();
    assert!(matches!(err, CrdtSetupError::PrimaryKeyMissing { .. }));
}

#[test]
fn insert_populates_column_hlcs_and_marks_table_dirty() {
    let conn = setup_trigger_fixture();

    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-seed')"),
        [],
    )
    .unwrap();

    let (hlcs_json,): (String,) = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN} FROM items WHERE id = 'i1'"),
            [],
            |r| Ok((r.get(0)?,)),
        )
        .unwrap();
    // The map should carry each tracked (non-PK, non-meta) column keyed to
    // the inserted HLC.
    let parsed: serde_json::Value = serde_json::from_str(&hlcs_json).unwrap();
    assert_eq!(parsed["name"], "hlc-seed");
    assert_eq!(parsed["body"], "hlc-seed");

    let dirty: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dirty, 1);
}

#[test]
fn missing_triggers_enabled_config_defaults_to_enabled_for_all_triggers() {
    let conn = setup_trigger_fixture();
    conn.execute(
        &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = 'triggers_enabled'"),
        [],
    )
    .unwrap();

    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-1')"),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("UPDATE items SET body = 'b2', {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'i1'"),
        [],
    )
    .unwrap();

    let hlcs_json: String = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN} FROM items WHERE id = 'i1'"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&hlcs_json).unwrap();
    assert_eq!(parsed["body"], "hlc-2");

    conn.execute("DELETE FROM items WHERE id = 'i1'", [])
        .unwrap();

    let delete_events: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {DELETED_ROWS_TABLE}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(delete_events, 1);

    let dirty_tables: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        dirty_tables, 2,
        "INSERT/UPDATE and delete-log triggers must run"
    );
}

#[test]
fn update_advances_only_changed_columns_hlc() {
    let conn = setup_trigger_fixture();

    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-1')"),
        [],
    )
    .unwrap();
    // Only `body` changes; `name` stays the same.
    conn.execute(
        &format!("UPDATE items SET body = 'b2', {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'i1'"),
        [],
    )
    .unwrap();

    let (hlcs_json,): (String,) = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN} FROM items WHERE id = 'i1'"),
            [],
            |r| Ok((r.get(0)?,)),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&hlcs_json).unwrap();
    assert_eq!(parsed["name"], "hlc-1", "unchanged column keeps its HLC");
    assert_eq!(parsed["body"], "hlc-2", "changed column advances its HLC");
}

#[test]
fn update_that_touches_only_meta_column_does_not_mark_dirty() {
    let conn = setup_trigger_fixture();
    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-1')"),
        [],
    )
    .unwrap();
    // Clear the dirty entry from the INSERT to measure just the UPDATE.
    conn.execute(
        &format!("DELETE FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'"),
        [],
    )
    .unwrap();

    // Bump only the row-level HLC column (a meta column, not in
    // cols_to_track). No tracked column changed, so the dirty entry must
    // not reappear.
    conn.execute(
        &format!("UPDATE items SET {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'i1'"),
        [],
    )
    .unwrap();

    let dirty: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dirty, 0, "meta-only UPDATE must not re-mark items dirty");
}

#[test]
fn delete_records_event_row_and_marks_deleted_rows_dirty() {
    let conn = setup_trigger_fixture();
    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-1')"),
        [],
    )
    .unwrap();

    conn.execute("DELETE FROM items WHERE id = 'i1'", [])
        .unwrap();

    let (table_name, row_pks): (String, String) = conn
        .query_row(
            &format!("SELECT table_name, row_pks FROM {DELETED_ROWS_TABLE}"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(table_name, "items");
    assert_eq!(row_pks, r#"{"id":"i1"}"#);

    let dirty: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = ?"),
            [DELETED_ROWS_TABLE],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dirty, 1);
}

#[test]
fn triggers_disabled_flag_suppresses_all_three_triggers() {
    let conn = setup_trigger_fixture();
    conn.execute(
        &format!("UPDATE {TABLE_CRDT_CONFIGS} SET value = '0' WHERE key = 'triggers_enabled'"),
        [],
    )
    .unwrap();

    // INSERT then UPDATE then DELETE: none should touch dirty_tables or
    // deleted_rows.
    conn.execute(
        &format!("INSERT INTO items (id, name, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'b', 'hlc-1')"),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("UPDATE items SET body = 'b2', {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'i1'"),
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM items WHERE id = 'i1'", [])
        .unwrap();

    let dirty: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_CRDT_DIRTY_TABLES}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dirty, 0);

    let delete_events: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {DELETED_ROWS_TABLE}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(delete_events, 0);
}
