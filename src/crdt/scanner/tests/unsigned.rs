//! Every column a scan ships carries the signature its write made, and a
//! scan refuses a column that has an HLC but no signature: nothing unsigned
//! leaves the store (spec 003, FR-001, FR-004).

use super::*;
use crate::db::error::DatabaseError;

#[test]
fn a_column_written_past_the_triggers_fails_the_scan() {
    let (conn, hlc, dev) = make_fixture();
    create_crdt_table(&conn, "items", "name TEXT");
    // Triggers off: the row gets its HLCs by hand, as a write past the
    // crate would leave it, but no signature.
    conn.execute(
        &format!("UPDATE {TABLE_CRDT_CONFIGS} SET value = '0' WHERE key = 'triggers_enabled'"),
        [],
    )
    .unwrap();
    let ts = hlc.new_timestamp().unwrap().to_string();
    conn.execute(
        &format!(
            "INSERT INTO items (id, name, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}) \
             VALUES ('i1', 'a', ?1, json_object('name', ?1))"
        ),
        [&ts],
    )
    .unwrap();

    let err = scan_table_for_local_changes(
        &conn,
        "items",
        None,
        &dev.to_string(),
        ScanFilters::default(),
    )
    .unwrap_err();

    match err {
        DatabaseError::UnsignedColumn {
            table,
            row_pks,
            column,
        } => {
            assert_eq!(table, "items");
            assert_eq!(row_pks, r#"{"id":"i1"}"#);
            assert_eq!(column, "name");
        }
        other => panic!("expected UnsignedColumn, got {other:?}"),
    }
}

#[test]
fn every_scanned_column_carries_the_signature_its_write_made() {
    let (conn, hlc, dev) = make_fixture();
    create_crdt_table(&conn, "items", "name TEXT");
    insert_row_via_transformer(
        &conn,
        &hlc,
        "INSERT INTO items (id, name) VALUES ('i1', 'a')",
    );
    let changes = scan_table_for_local_changes(
        &conn,
        "items",
        None,
        &dev.to_string(),
        ScanFilters::default(),
    )
    .unwrap();
    use crate::signature::SignatureProvider;
    let signer = crate::TestSigner::new("local");
    assert!(!changes.is_empty());
    for change in &changes {
        let sig = change.sig.as_ref().expect("every shipped column is signed");
        assert_eq!(
            signer.verify_column(&crate::crdt::apply::column_sig_preimage(change), sig),
            crate::Verdict::Valid,
            "{change:?}"
        );
    }
}
