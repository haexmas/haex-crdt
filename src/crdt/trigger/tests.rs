//! Tests for the CRDT trigger installer.
//!
//! Four tests port directly from haex-vault (column-management on ALTER
//! TABLE); the remaining tests exercise the trimmed trigger surface end-to-end
//! against an in-memory SQLite database with test UDFs registered for
//! `gen_uuid` and `current_hlc`.

mod blob_pk;
mod firing;
mod key_rules;
mod misplaced;
mod no_sync;
mod null_column_hlcs;
mod unique_rules;
mod upsert_dirty_conflict;

use super::*;
use crate::crdt::columns::{HLC_FUNCTION_NAME, UUID_FUNCTION_NAME};
use crate::db::error::DatabaseError;
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_CRDT_DIRTY_TABLES};
use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;
use std::sync::atomic::{AtomicU64, Ordering};

fn register_test_udfs(conn: &Connection) {
    static UUID_COUNTER: AtomicU64 = AtomicU64::new(0);
    static HLC_COUNTER: AtomicU64 = AtomicU64::new(0);

    conn.create_scalar_function(
        UUID_FUNCTION_NAME,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        |_| {
            Ok(format!(
                "test-uuid-{}",
                UUID_COUNTER.fetch_add(1, Ordering::Relaxed)
            ))
        },
    )
    .expect("register gen_uuid");

    conn.create_scalar_function(
        HLC_FUNCTION_NAME,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        |_| {
            Ok(format!(
                "hlc-{:016}",
                HLC_COUNTER.fetch_add(1, Ordering::Relaxed)
            ))
        },
    )
    .expect("register current_hlc");

    crate::register_sign_column_udf(
        conn,
        std::sync::Arc::new(crate::TestSigner::new("local")),
        crate::ConnectionContext::new(),
    )
    .expect("register haex_sign_column");
}

/// Create the CRDT bookkeeping tables the triggers read (`configs`) and write
/// (`dirty_tables`), plus the delete-event log the BEFORE-DELETE trigger
/// appends to. Shapes mirror the migration in `haex-vault` so a schema
/// divergence shows up immediately.
fn setup_crdt_bookkeeping(conn: &Connection) {
    conn.execute_batch(&format!(
        "CREATE TABLE {TABLE_CRDT_CONFIGS} (
             key TEXT PRIMARY KEY NOT NULL,
             value TEXT,
             type TEXT
         );
         CREATE TABLE {TABLE_CRDT_DIRTY_TABLES} (
             table_name TEXT PRIMARY KEY NOT NULL,
             last_modified TEXT
         );
         INSERT INTO {TABLE_CRDT_CONFIGS} (key, value, type)
         VALUES ('triggers_enabled', '1', 'boolean');

         CREATE TABLE {DELETED_ROWS_TABLE} (
             id TEXT PRIMARY KEY NOT NULL,
             table_name TEXT NOT NULL,
             row_pks TEXT NOT NULL,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .expect("setup CRDT bookkeeping tables");
    conn.execute_batch(include_str!("../../db/migrations/sql/0005_resend.sql"))
        .expect("resend queue");
}

// -------------------------------------------------------------------------
// ensure_crdt_columns — direct port from haex-vault
// -------------------------------------------------------------------------

#[test]
fn ensure_crdt_columns_adds_all_three_when_missing() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_table (id TEXT PRIMARY KEY NOT NULL, name TEXT)",
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let result = ensure_crdt_columns(&tx, "test_table").unwrap();
    assert!(result, "should have added columns");
    tx.commit().unwrap();

    let columns = get_table_schema(&conn, "test_table").unwrap();
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert!(names.contains(&HLC_TIMESTAMP_COLUMN));
    assert!(names.contains(&COLUMN_HLCS_COLUMN));
    assert!(names.contains(&COLUMN_SIGS_COLUMN));
}

#[test]
fn ensure_crdt_columns_is_idempotent_when_columns_present() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE test_table (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT,
                {HLC_TIMESTAMP_COLUMN} TEXT,
                {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
                {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
            )"
        ),
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let result = ensure_crdt_columns(&tx, "test_table").unwrap();
    assert!(!result, "should not have added any columns");
    tx.commit().unwrap();
}

#[test]
fn ensure_crdt_columns_backfills_partial_state() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE test_table (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT,
                {HLC_TIMESTAMP_COLUMN} TEXT
            )"
        ),
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let result = ensure_crdt_columns(&tx, "test_table").unwrap();
    assert!(result, "should have added missing columns");
    tx.commit().unwrap();

    let names: Vec<String> = get_table_schema(&conn, "test_table")
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert!(names.contains(&HLC_TIMESTAMP_COLUMN.to_string()));
    assert!(names.contains(&COLUMN_HLCS_COLUMN.to_string()));
    assert!(names.contains(&COLUMN_SIGS_COLUMN.to_string()));
}

#[test]
fn ensure_crdt_columns_returns_false_on_nonexistent_table() {
    let conn = Connection::open_in_memory().unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    let result = ensure_crdt_columns(&tx, "nonexistent_table").unwrap();
    assert!(!result);
}

// -------------------------------------------------------------------------
// End-to-end trigger firing (new coverage; haex-vault leaves this to
// commands_tests and integration tests we do not port here).
// -------------------------------------------------------------------------

fn setup_trigger_fixture() -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);

    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL,
             name TEXT,
             body TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .expect("create items table");

    let tx = conn.unchecked_transaction().unwrap();
    assert!(matches!(
        setup_triggers_for_table(&tx, "items", false).unwrap(),
        TriggerSetupResult::Success
    ));
    tx.commit().unwrap();

    conn
}

#[test]
fn recreate_triggers_replaces_existing_triggers_without_error() {
    let conn = setup_trigger_fixture();
    let tx = conn.unchecked_transaction().unwrap();
    // Calling with recreate=true drops the existing triggers first; a second
    // install must therefore succeed without a "trigger already exists" error.
    assert!(matches!(
        setup_triggers_for_table(&tx, "items", true).unwrap(),
        TriggerSetupResult::Success
    ));
    tx.commit().unwrap();
}

#[test]
fn drop_triggers_removes_all_three_installed_triggers() {
    let conn = setup_trigger_fixture();

    let count_before: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'z_dirty_items_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count_before, 3, "expected 3 triggers after setup");

    let tx = conn.unchecked_transaction().unwrap();
    drop_triggers_for_table(&tx, "items").unwrap();
    tx.commit().unwrap();

    let count_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'z_dirty_items_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count_after, 0);
}

#[test]
fn setup_on_deleted_rows_table_does_not_install_self_referencing_delete_trigger() {
    // haex_deleted_rows is the delete-event log; a DELETE trigger on it would
    // recursively log its own cleanup DELETEs. Guard against regressions.
    let conn = Connection::open_in_memory().unwrap();
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);

    let tx = conn.unchecked_transaction().unwrap();
    assert!(matches!(
        setup_triggers_for_table(&tx, DELETED_ROWS_TABLE, false).unwrap(),
        TriggerSetupResult::Success
    ));
    tx.commit().unwrap();

    let delete_trigger_name = format!("z_dirty_{DELETED_ROWS_TABLE}_delete");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?",
            [&delete_trigger_name],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0, "no DELETE trigger on the delete-event log itself");
}

#[test]
fn ensure_on_deleted_rows_table_is_idempotent_without_delete_trigger() {
    let conn = Connection::open_in_memory().unwrap();
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);

    let tx = conn.unchecked_transaction().unwrap();
    assert_eq!(
        ensure_crdt_columns_and_triggers(&tx, DELETED_ROWS_TABLE).unwrap(),
        (false, true)
    );
    tx.commit().unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    assert_eq!(
        ensure_crdt_columns_and_triggers(&tx, DELETED_ROWS_TABLE).unwrap(),
        (false, false)
    );
}

#[test]
fn setup_recreates_any_missing_trigger() {
    let conn = setup_trigger_fixture();
    conn.execute_batch(
        "DROP TRIGGER z_dirty_items_update;
         DROP TRIGGER z_dirty_items_delete;",
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let result = ensure_crdt_columns_and_triggers(&tx, "items").unwrap();
    tx.commit().unwrap();

    assert_eq!(result, (false, true));
    let trigger_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'z_dirty_items_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(trigger_count, 3);
}

#[test]
fn setup_rejects_unsafe_tracked_column_names_before_sql_generation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE items (
                id TEXT PRIMARY KEY NOT NULL,
                \"bad'column\" TEXT,
                {HLC_TIMESTAMP_COLUMN} TEXT
            )"
        ),
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let err = setup_triggers_for_table(&tx, "items", false).unwrap_err();
    assert!(matches!(err, CrdtSetupError::UnsafeIdentifier { .. }));
}

#[test]
fn setup_rejects_unsafe_primary_key_names_before_sql_generation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        &format!(
            "CREATE TABLE items (
                \"bad\"\"key\" TEXT PRIMARY KEY NOT NULL,
                {HLC_TIMESTAMP_COLUMN} TEXT
            )"
        ),
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let err = setup_triggers_for_table(&tx, "items", false).unwrap_err();
    assert!(matches!(err, CrdtSetupError::UnsafeIdentifier { .. }));
}

#[test]
fn setup_accepts_hyphenated_column_names() {
    let conn = Connection::open_in_memory().unwrap();
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL,
             \"display-name\" TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    setup_triggers_for_table(&tx, "items", false).unwrap();
    tx.commit().unwrap();

    conn.execute(
        &format!("INSERT INTO items (id, \"display-name\", {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', 'hlc-1')"),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("UPDATE items SET \"display-name\" = 'b', {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'i1'"),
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
    assert_eq!(parsed["display-name"], "hlc-2");
}

#[test]
fn ensure_crdt_columns_and_triggers_installs_both_on_bare_table() {
    let conn = Connection::open_in_memory().unwrap();
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, name TEXT)",
        [],
    )
    .unwrap();

    let tx = conn.unchecked_transaction().unwrap();
    let (cols_added, triggers_created) = ensure_crdt_columns_and_triggers(&tx, "items").unwrap();
    tx.commit().unwrap();

    assert!(cols_added);
    assert!(triggers_created);

    let trigger_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'z_dirty_items_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(trigger_count, 3);
}

#[test]
fn is_safe_identifier_accepts_alnum_underscore_hyphen_rejects_empty_and_symbols() {
    assert!(is_safe_identifier("plain"));
    assert!(is_safe_identifier("with_underscore"));
    assert!(is_safe_identifier("with-hyphen"));
    assert!(is_safe_identifier("digits123"));

    assert!(!is_safe_identifier(""));
    assert!(!is_safe_identifier("with space"));
    assert!(!is_safe_identifier("quotes\""));
    assert!(!is_safe_identifier("semi;colon"));
}

#[test]
fn crdt_setup_error_converts_into_database_error_crdt_setup_variant() {
    let err = CrdtSetupError::PrimaryKeyMissing {
        table_name: "t".to_string(),
    };
    let db_err: DatabaseError = err.into();
    assert!(matches!(db_err, DatabaseError::CrdtSetup(_)));
}
