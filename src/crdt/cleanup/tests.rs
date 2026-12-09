//! Tests for the cleanup module.
//!
//! Delete-log retention (RetentionPolicy branches, the before_prune hook
//! contract, stats); the FK-guard mechanics live in `tests/fk_guard.rs`.
//! All tests run against in-memory SQLite; there is no filesystem
//! interaction.

use super::*;
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
};
use rusqlite::Connection;

mod fk_guard;
mod wide_time;

// -----------------------------------------------------------------------
// Delete-log retention
// -----------------------------------------------------------------------

/// One day of HLC time. The time part is uhlc's `NTP64` (whole seconds in the
/// upper 32 bits, the fraction of a second in the lower 32), not a nanosecond
/// count; `ntp64_day_matches_uhlc` pins this value to uhlc's own conversion.
const TICKS_PER_DAY: u64 = 86_400 << 32;

#[test]
fn ntp64_day_matches_uhlc() {
    let day = uhlc::NTP64::from(std::time::Duration::from_secs(86_400));
    assert_eq!(day.as_u64(), TICKS_PER_DAY);
}

/// Encodes an HLC string in uhlc's on-the-wire format: `<decimal time>/<hex node>`.
/// A zero-padded 16-digit time keeps the full HLC strings readable in the
/// assertions; the comparison itself ignores leading zeros.
fn hlc_at(ticks: u64) -> String {
    format!("{ticks:016}/deadbeef")
}

fn setup_cleanup_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE {TABLE_CRDT_CONFIGS} (
             key TEXT PRIMARY KEY NOT NULL,
             value TEXT,
             type TEXT
         );
         CREATE TABLE {DELETED_ROWS_TABLE} (
             id TEXT PRIMARY KEY NOT NULL,
             table_name TEXT NOT NULL,
             row_pks TEXT NOT NULL,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .unwrap();
    conn.execute_batch(include_str!("../../db/migrations/sql/0005_resend.sql"))
        .expect("resend queue");
    conn
}

fn insert_delete_log_row(conn: &Connection, id: &str, hlc: &str) {
    conn.execute(
        &format!(
            "INSERT INTO {DELETED_ROWS_TABLE} (id, table_name, row_pks, {HLC_TIMESTAMP_COLUMN}) \
             VALUES (?1, 'items', '{{\"id\":\"x\"}}', ?2)"
        ),
        [id, hlc],
    )
    .unwrap();
}

/// Inserts a tombstone that cannot yet be covered by an anti-resurrection anchor.
fn insert_delete_log_row_without_hlc(conn: &Connection, id: &str) {
    conn.execute(
        &format!(
            "INSERT INTO {DELETED_ROWS_TABLE} (id, table_name, row_pks, {HLC_TIMESTAMP_COLUMN}) \
             VALUES (?1, 'items', '{{\"id\":\"x\"}}', NULL)"
        ),
        [id],
    )
    .unwrap();
}

fn set_current_hlc(conn: &Connection, hlc: &str) {
    conn.execute(
        &format!(
            "INSERT OR REPLACE INTO {TABLE_CRDT_CONFIGS} (key, type, value) \
             VALUES ('hlc_timestamp', 'hlc', ?1)"
        ),
        [hlc],
    )
    .unwrap();
}

fn count_delete_log(conn: &Connection) -> i64 {
    conn.query_row(
        &format!("SELECT COUNT(*) FROM {DELETED_ROWS_TABLE}"),
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn retention_all_deletes_every_delete_log_row() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(1));
    insert_delete_log_row(&conn, "b", &hlc_at(2));
    insert_delete_log_row(&conn, "c", &hlc_at(3));
    assert_eq!(count_delete_log(&conn), 3);

    let result = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| Ok(())).unwrap();
    assert_eq!(result.rows_deleted, 3);
    assert_eq!(count_delete_log(&conn), 0);
}

#[test]
fn retention_all_reports_max_pruned_hlc() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(5));
    insert_delete_log_row(&conn, "b", &hlc_at(10));
    insert_delete_log_row(&conn, "c", &hlc_at(3));

    let result = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| Ok(())).unwrap();
    assert_eq!(result.max_pruned_hlc, Some(hlc_at(10)));
}

#[test]
fn max_pruned_hlc_breaks_a_time_tie_by_node_id() {
    // An anchor set to the smaller node would sit below a pruned entry.
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "low", "10/1");
    insert_delete_log_row(&conn, "high", "10/ff");

    let result = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| Ok(())).unwrap();
    assert_eq!(result.max_pruned_hlc.as_deref(), Some("10/ff"));
}

#[test]
fn retention_all_keeps_rows_without_an_anchorable_hlc() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "anchorable", &hlc_at(5));
    insert_delete_log_row_without_hlc(&conn, "unanchorable");

    let result = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| Ok(())).unwrap();

    assert_eq!(result.rows_deleted, 1);
    assert_eq!(result.max_pruned_hlc, Some(hlc_at(5)));
    assert_eq!(count_delete_log(&conn), 1);
    let remaining_id: String = conn
        .query_row(&format!("SELECT id FROM {DELETED_ROWS_TABLE}"), [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining_id, "unanchorable");
}

#[test]
fn retention_all_on_empty_log_is_a_noop_with_none_max() {
    let mut conn = setup_cleanup_db();
    let result = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| Ok(())).unwrap();
    assert_eq!(result.rows_deleted, 0);
    assert_eq!(result.max_pruned_hlc, None);
}

#[test]
fn retention_time_based_prunes_only_entries_older_than_cutoff() {
    let mut conn = setup_cleanup_db();
    // "Now" is day 10; retention is 3 days → cutoff = day 7.
    set_current_hlc(&conn, &hlc_at(10 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "old_1", &hlc_at(TICKS_PER_DAY));
    insert_delete_log_row(&conn, "old_2", &hlc_at(5 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "borderline", &hlc_at(7 * TICKS_PER_DAY - 1));
    insert_delete_log_row(&conn, "fresh_1", &hlc_at(8 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "fresh_2", &hlc_at(9 * TICKS_PER_DAY));

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 3 },
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.rows_deleted, 3, "old_1, old_2, borderline");
    assert_eq!(count_delete_log(&conn), 2);
    assert_eq!(result.max_pruned_hlc, Some(hlc_at(7 * TICKS_PER_DAY - 1)));
}

#[test]
fn retention_window_is_days_of_real_hlc_time() {
    use std::time::Duration;
    use uhlc::{Timestamp, NTP64};

    let mut conn = setup_cleanup_db();
    let id = uhlc::ID::try_from([1u8]).unwrap();
    let stamp = |secs: u64| Timestamp::new(NTP64::from(Duration::from_secs(secs)), id).to_string();
    let day = 86_400;
    // A 30-day window at day 100 keeps day 71 and prunes day 69. With the
    // window read as nanoseconds it would end near day 93 and prune both.
    set_current_hlc(&conn, &stamp(100 * day));
    insert_delete_log_row(&conn, "stale", &stamp(69 * day));
    insert_delete_log_row(&conn, "kept_a", &stamp(71 * day));
    insert_delete_log_row(&conn, "kept_b", &stamp(80 * day));

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 30 },
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.rows_deleted, 1);
    assert_eq!(count_delete_log(&conn), 2);
}

#[test]
fn retention_time_based_is_a_noop_when_no_current_hlc_recorded() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(1));
    // No `hlc_timestamp` row in the config table.

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 1 },
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.rows_deleted, 0);
    assert_eq!(result.max_pruned_hlc, None);
    assert_eq!(count_delete_log(&conn), 1);
}

#[test]
fn retention_time_based_all_entries_fresher_than_cutoff_is_noop() {
    let mut conn = setup_cleanup_db();
    set_current_hlc(&conn, &hlc_at(10 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "fresh", &hlc_at(9 * TICKS_PER_DAY));

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 3 },
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.rows_deleted, 0);
    assert_eq!(result.max_pruned_hlc, None);
    assert_eq!(count_delete_log(&conn), 1);
}

#[test]
fn retention_time_based_uses_same_cutoff_before_and_after_hook() {
    let mut conn = setup_cleanup_db();
    set_current_hlc(&conn, &hlc_at(10 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "old", &hlc_at(5 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "fresh", &hlc_at(8 * TICKS_PER_DAY));

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 3 },
        |tx, max_hlc| {
            assert_eq!(max_hlc, Some(hlc_at(5 * TICKS_PER_DAY).as_str()));
            set_current_hlc(tx, &hlc_at(20 * TICKS_PER_DAY));
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(result.rows_deleted, 1);
    assert_eq!(result.max_pruned_hlc, Some(hlc_at(5 * TICKS_PER_DAY)));
    let remaining_id: String = conn
        .query_row(&format!("SELECT id FROM {DELETED_ROWS_TABLE}"), [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining_id, "fresh");
}

#[test]
fn retention_time_based_days_zero_is_equivalent_to_all() {
    let mut conn = setup_cleanup_db();
    set_current_hlc(&conn, &hlc_at(10 * TICKS_PER_DAY));
    insert_delete_log_row(&conn, "a", &hlc_at(1));
    insert_delete_log_row(&conn, "b", &hlc_at(10 * TICKS_PER_DAY - 1));

    let result = cleanup_deleted_rows(
        &mut conn,
        RetentionPolicy::TimeBasedDays { days: 0 },
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(result.rows_deleted, 2);
}

#[test]
fn before_prune_hook_receives_max_pruned_hlc_before_delete() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(5));
    insert_delete_log_row(&conn, "b", &hlc_at(10));

    let observed = std::sync::Mutex::new(None::<String>);
    let observed_count_at_hook = std::sync::Mutex::new(-1i64);

    cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |tx, max_hlc| {
        *observed.lock().unwrap() = max_hlc.map(String::from);
        let count: i64 = tx
            .query_row(
                &format!("SELECT COUNT(*) FROM {DELETED_ROWS_TABLE}"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        *observed_count_at_hook.lock().unwrap() = count;
        Ok(())
    })
    .unwrap();

    assert_eq!(
        observed.lock().unwrap().as_deref(),
        Some(hlc_at(10).as_str())
    );
    assert_eq!(
        *observed_count_at_hook.lock().unwrap(),
        2,
        "the hook must run BEFORE the DELETE — rows must still be present"
    );
}

#[test]
fn before_prune_hook_error_aborts_transaction_and_leaves_log_intact() {
    let mut conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(1));

    let err = cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |_, _| {
        Err(DatabaseError::StatementError {
            reason: "hook said no".to_string(),
        })
    })
    .unwrap_err();
    match err {
        DatabaseError::StatementError { reason } => assert_eq!(reason, "hook said no"),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(count_delete_log(&conn), 1, "delete must have rolled back");
}

#[test]
fn before_prune_hook_can_write_to_transaction_and_commits_atomically() {
    let mut conn = setup_cleanup_db();
    // A caller-owned anchor table the hook writes into.
    conn.execute(
        "CREATE TABLE my_anchor (id INTEGER PRIMARY KEY CHECK (id = 1), max_hlc TEXT NOT NULL)",
        [],
    )
    .unwrap();
    insert_delete_log_row(&conn, "a", &hlc_at(42));

    cleanup_deleted_rows(&mut conn, RetentionPolicy::All, |tx, max_hlc| {
        let hlc = max_hlc.expect("test setup guarantees a max");
        tx.execute(
            "INSERT OR REPLACE INTO my_anchor (id, max_hlc) VALUES (1, ?1)",
            [hlc],
        )?;
        Ok(())
    })
    .unwrap();

    let stored: String = conn
        .query_row("SELECT max_hlc FROM my_anchor WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, hlc_at(42));
    assert_eq!(count_delete_log(&conn), 0);
}

// -----------------------------------------------------------------------
// Stats
// -----------------------------------------------------------------------

fn create_synced_table(conn: &Connection, name: &str) {
    conn.execute(
        &format!(
            "CREATE TABLE {name} (
                 id TEXT PRIMARY KEY NOT NULL,
                 body TEXT,
                 {HLC_TIMESTAMP_COLUMN} TEXT,
                 {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
                 {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
             )"
        ),
        [],
    )
    .unwrap();
}

#[test]
fn stats_counts_live_rows_across_crdt_tables_only() {
    let conn = setup_cleanup_db();
    create_synced_table(&conn, "items");
    create_synced_table(&conn, "notes");
    // Synced, though `'%_no_sync'` matches its name as a LIKE pattern.
    create_synced_table(&conn, "casino_sync");
    // A local table carries no CRDT columns and is not counted.
    conn.execute(
        "CREATE TABLE local_cache_no_sync (id TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();

    conn.execute(
        &format!("INSERT INTO items (id, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i1', 'a', '1/n')"),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("INSERT INTO items (id, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('i2', 'b', '1/n')"),
        [],
    )
    .unwrap();
    conn.execute(
        &format!("INSERT INTO notes (id, body, {HLC_TIMESTAMP_COLUMN}) VALUES ('n1', 'x', '1/n')"),
        [],
    )
    .unwrap();

    let stats = get_crdt_stats(&conn).unwrap();
    assert_eq!(stats.crdt_table_count, 3);
    assert_eq!(stats.live_row_count, 3);
    assert_eq!(stats.delete_log_row_count, 0);
}

#[test]
fn stats_reports_delete_log_row_count() {
    let conn = setup_cleanup_db();
    insert_delete_log_row(&conn, "a", &hlc_at(1));
    insert_delete_log_row(&conn, "b", &hlc_at(2));

    let stats = get_crdt_stats(&conn).unwrap();
    assert_eq!(stats.delete_log_row_count, 2);
    assert_eq!(
        stats.crdt_table_count, 0,
        "delete-log table itself excluded"
    );
}

#[test]
fn stats_empty_db_reports_zeroes() {
    let conn = setup_cleanup_db();
    let stats = get_crdt_stats(&conn).unwrap();
    assert_eq!(stats.crdt_table_count, 0);
    assert_eq!(stats.live_row_count, 0);
    assert_eq!(stats.delete_log_row_count, 0);
}
