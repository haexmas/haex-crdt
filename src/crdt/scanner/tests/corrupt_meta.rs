//! A corrupt per-column HLC map fails the scan instead of reading as empty,
//! which would ship every column under the row HLC. A signature column that
//! is not a JSON object holds no signature, so the scan refuses it.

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
fn a_signature_column_that_is_not_a_json_object_fails_the_scan() {
    // It holds no signature the scan could ship, and nothing ships unsigned.
    let err = scan_after_setting(COLUMN_SIGS_COLUMN, "policy-owned bytes").unwrap_err();
    assert!(
        matches!(err, DatabaseError::UnsignedColumn { .. }),
        "got {err:?}"
    );
}
