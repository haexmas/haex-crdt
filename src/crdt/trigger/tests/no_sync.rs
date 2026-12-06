//! The column-level `_no_sync` rule: a column that never ships must not be
//! tracked either, for a consumer column and for the structural CRDT
//! metadata columns, which carry the suffix too.

use super::*;

/// Fixture carrying two plain columns and one `_no_sync` column, so the
/// rule is pinned as "skip exactly the suffixed one" rather than "skip
/// something".
fn setup_no_sync_column() -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL,
             value TEXT,
             local_meta TEXT,
             last_pull_cursor_no_sync TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .expect("create items table");
    let tx = conn.unchecked_transaction().unwrap();
    setup_triggers_for_table(&tx, "items", false).unwrap();
    tx.commit().unwrap();
    conn
}

#[test]
fn no_sync_suffixed_column_is_not_tracked() {
    let conn = setup_no_sync_column();
    let tracked = tracked_columns_of(&update_trigger_ddl(&conn, "items"));
    // A column that can never ship must not advance the row's CRDT
    // bookkeeping either — a write to it would mark the row dirty and queue
    // a sync round for a change that can never leave.
    assert_eq!(
        tracked,
        vec!["\"value\"".to_string(), "\"local_meta\"".to_string()],
        "only the plain columns may be tracked"
    );
}

#[test]
fn update_of_no_sync_suffixed_column_does_not_mark_dirty() {
    let conn = setup_no_sync_column();
    conn.execute(
        &format!(
            "INSERT INTO items (id, value, last_pull_cursor_no_sync, {HLC_TIMESTAMP_COLUMN})
             VALUES ('r1', 'v', 'cursor-1', 'hlc-1')"
        ),
        [],
    )
    .unwrap();
    // Clear the dirty entry left by the INSERT so the UPDATE assertion is
    // unambiguous.
    conn.execute(
        &format!("DELETE FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'"),
        [],
    )
    .unwrap();

    conn.execute(
        &format!(
            "UPDATE items SET last_pull_cursor_no_sync = 'cursor-2', \
             {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 'r1'"
        ),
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
    assert_eq!(
        dirty, 0,
        "writing a `_no_sync` column must not queue a sync round for a \
         change that can never travel"
    );
}

// -------------------------------------------------------------------------
// D-4 (revised): the `_no_sync` suffix on columns is the sole skip rule.
// Structural CRDT metadata columns follow the same convention and are
// caught by it.
// -------------------------------------------------------------------------

/// Reads the raw SQL body of the AFTER-UPDATE trigger for `table_name` from
/// `sqlite_master`. The tests below rely on this to inspect the emitted DDL.
fn update_trigger_ddl(conn: &Connection, table_name: &str) -> String {
    let trigger_name = format!("z_dirty_{table_name}_update");
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?",
        [&trigger_name],
        |r| r.get::<_, String>(0),
    )
    .expect("update trigger must exist")
}

/// Extracts the tracked-column list from an `AFTER UPDATE OF ... ON` trigger
/// header. Returns the column names verbatim (still quoted).
fn tracked_columns_of(sql: &str) -> Vec<String> {
    let after = sql
        .split("AFTER UPDATE OF ")
        .nth(1)
        .expect("trigger must emit AFTER UPDATE OF form");
    let list = after
        .split(" ON ")
        .next()
        .expect("`ON <table>` must follow the column list");
    list.split(',').map(|s| s.trim().to_string()).collect()
}

#[test]
fn installer_skips_structural_metadata_via_no_sync_suffix() {
    // Verifies the three structural CRDT metadata columns are skipped via
    // the same `_no_sync` suffix rule that skips consumer-declared
    // `_no_sync` columns. Their names all end in `_no_sync`, so neither the
    // installer nor the scanner needs a hardcoded exemption — the suffix
    // assertion below is what makes that exemption-free predicate correct.
    let conn = setup_trigger_fixture();
    let sql = update_trigger_ddl(&conn, "items");

    let tracked = tracked_columns_of(&sql);
    // Fixture table `items` carries id (PK), name, body, and the three
    // metadata columns. The tracked list is exactly {name, body} — metadata
    // columns are excluded via the `_no_sync` suffix rule.
    assert_eq!(
        tracked,
        vec!["\"name\"".to_string(), "\"body\"".to_string()],
        "tracked list must be exactly the non-metadata non-PK columns"
    );
    for meta in [HLC_TIMESTAMP_COLUMN, COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN] {
        assert!(
            meta.ends_with("_no_sync"),
            "invariant: structural metadata name {meta} must follow the `_no_sync` suffix convention"
        );
        assert!(
            !tracked.iter().any(|c| c == &format!("\"{meta}\"")),
            "structural metadata column {meta} must not be tracked"
        );
    }
}

#[test]
fn update_of_regular_column_still_marks_dirty() {
    let conn = Connection::open_in_memory().unwrap();
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id INTEGER PRIMARY KEY,
             value TEXT,
             local_meta_no_sync TEXT,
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
        &format!(
            "INSERT INTO items (id, value, local_meta_no_sync, {HLC_TIMESTAMP_COLUMN})
             VALUES (1, 'v1', 'm1', 'hlc-1')"
        ),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("DELETE FROM {TABLE_CRDT_DIRTY_TABLES} WHERE table_name = 'items'"),
        [],
    )
    .unwrap();

    conn.execute(
        &format!("UPDATE items SET value = 'v2', {HLC_TIMESTAMP_COLUMN} = 'hlc-2' WHERE id = 1"),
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
    assert_eq!(
        dirty, 1,
        "UPDATE OF a regular (non-suffixed) column must mark the row dirty"
    );
}

#[test]
fn after_update_trigger_uses_explicit_column_list() {
    // Locks the perf-important emission form: the AFTER-UPDATE trigger must
    // list its tracked columns explicitly so an UPDATE that touches only
    // skipped columns does not fire the trigger at all.
    let conn = setup_trigger_fixture();
    let sql = update_trigger_ddl(&conn, "items");

    // Fixture table `items` has tracked columns `name` and `body`.
    assert!(
        sql.contains("AFTER UPDATE OF"),
        "trigger must use `AFTER UPDATE OF <cols>`, not bare `AFTER UPDATE ON`: {sql}"
    );
    assert!(sql.contains("\"name\""), "tracked col missing: {sql}");
    assert!(sql.contains("\"body\""), "tracked col missing: {sql}");
}
