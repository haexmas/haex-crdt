//! A corrupt per-column HLC or signature map fails the scan instead of
//! reading as empty: an empty HLC map would ship every column under the row
//! HLC, and an empty signature map would ship unsigned changes.

use super::*;
use crate::db::error::DatabaseError;

fn scan_after_setting(column: &str, raw: &str) -> Result<Vec<ColumnChange>, DatabaseError> {
    let (conn, hlc, dev) = make_fixture();
    create_crdt_table(&conn, "items", "name TEXT");
    insert_row_via_transformer(
        &conn,
        &hlc,
        "INSERT INTO items (id, name) VALUES ('i1', 'a')",
    );
    conn.execute(
        &format!("UPDATE items SET {column} = ?1 WHERE id = 'i1'"),
        [raw],
    )
    .unwrap();
    scan_table_for_local_changes(
        &conn,
        "items",
        None,
        &dev.to_string(),
        ScanFilters::default(),
    )
}

#[test]
fn a_corrupt_column_hlc_map_fails_the_scan() {
    let err = scan_after_setting(COLUMN_HLCS_COLUMN, "not json").unwrap_err();
    assert!(
        matches!(err, DatabaseError::SerializationError { .. }),
        "got {err:?}"
    );
}

#[test]
fn a_corrupt_column_sig_map_fails_the_scan() {
    let err = scan_after_setting(COLUMN_SIGS_COLUMN, "[1, 2]").unwrap_err();
    assert!(
        matches!(err, DatabaseError::SerializationError { .. }),
        "got {err:?}"
    );
}
