//! The crate migrations of spec 002 create the held-change and progress
//! tables, on a fresh store and on one that predates them.

use super::*;
use crate::table_names::{TABLE_HELD_GROUPS, TABLE_HELD_ROWS, TABLE_ORIGIN_PROGRESS};

const HELD_TABLES: [&str; 3] = [TABLE_HELD_GROUPS, TABLE_HELD_ROWS, TABLE_ORIGIN_PROGRESS];

#[test]
fn a_fresh_store_has_the_held_change_tables() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();

    for table in HELD_TABLES {
        assert!(table_exists(&conn, table), "{table}");
    }
}

#[test]
fn a_store_from_before_the_held_change_tables_gains_them() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    // Back to the state of a 0.5 store: the migrations creating or altering
    // them neither applied nor journaled.
    conn.execute_batch(&format!(
        "DROP TABLE {TABLE_HELD_GROUPS}; DROP TABLE {TABLE_HELD_ROWS}; \
         DROP TABLE {TABLE_ORIGIN_PROGRESS}; \
         DELETE FROM {TABLE_CRDT_MIGRATIONS} \
         WHERE migration_name IN \
             ('0003_held_groups', '0004_origin_progress', '0009_origin_progress_pending');"
    ))
    .unwrap();

    let report = run_migrations(&mut conn, &empty_source()).unwrap();

    assert_eq!(report.crate_applied, 3);
    for table in HELD_TABLES {
        assert!(table_exists(&conn, table), "{table}");
    }
}

#[test]
fn the_held_change_tables_are_never_synced() {
    for table in HELD_TABLES {
        assert!(table.ends_with("_no_sync"), "{table}");
    }
}
