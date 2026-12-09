//! Migration `0005_resend` creates the resend queue on a fresh store and
//! on a store from before signed changes, and the queue never gets CRDT
//! triggers.

use super::*;
use crate::db::init::ensure_triggers_for_all_tables;
use crate::table_names::TABLE_RESEND;

fn triggers_on(conn: &Connection, table: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND tbl_name=?",
        [table],
        |r| r.get(0),
    )
    .unwrap()
}

fn index_columns(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT ii.name FROM sqlite_master m, pragma_index_info(m.name) ii \
             WHERE m.type='index' AND m.tbl_name=?1 AND m.sql IS NOT NULL \
             ORDER BY ii.seqno",
        )
        .unwrap();
    stmt.query_map([TABLE_RESEND], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn a_fresh_store_has_the_resend_queue_without_triggers() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    ensure_triggers_for_all_tables(&mut conn).unwrap();

    assert!(table_exists(&conn, TABLE_RESEND));
    assert_eq!(triggers_on(&conn, TABLE_RESEND), 0);
    assert_eq!(index_columns(&conn), ["table_name", "delivered_at"]);
}

#[test]
fn a_store_from_before_signed_changes_gains_the_resend_queue() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    // Back to the state of a store from before signed changes: the newest
    // crate migration neither applied nor journaled.
    conn.execute_batch(&format!(
        "DROP TABLE {TABLE_RESEND}; \
         DELETE FROM {TABLE_CRDT_MIGRATIONS} WHERE migration_name IN ('0005_resend', '0006_resend_kept_against');"
    ))
    .unwrap();

    let report = run_migrations(&mut conn, &empty_source()).unwrap();
    ensure_triggers_for_all_tables(&mut conn).unwrap();

    assert_eq!(report.crate_applied, 2);
    assert!(table_exists(&conn, TABLE_RESEND));
    assert_eq!(triggers_on(&conn, TABLE_RESEND), 0);
    let kept_against: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM pragma_table_info('{TABLE_RESEND}') WHERE name = 'kept_against'"),
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept_against, 1);
}

#[test]
fn one_entry_per_column() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    let insert = format!(
        "INSERT INTO {TABLE_RESEND} (table_name, row_pks, column_name, delivered_at) \
         VALUES ('items', '{{\"id\":\"a\"}}', 'title', ?1)"
    );
    conn.execute(&insert, ["1/aa"]).unwrap();
    assert!(conn.execute(&insert, ["2/aa"]).is_err());
}
