//! `row_pks`: the PK allow-list, including its composite-PK
//! schema-declaration-order contract.

use super::super::*;

#[test]
fn row_pks_filter_restricts_scan_to_allow_listed_rows() {
    let (conn, hlc, dev) = make_fixture();
    create_crdt_table(&conn, "items", "name TEXT");
    insert_row_via_transformer(
        &conn,
        &hlc,
        "INSERT INTO items (id, name) VALUES ('i1', 'a')",
    );
    insert_row_via_transformer(
        &conn,
        &hlc,
        "INSERT INTO items (id, name) VALUES ('i2', 'b')",
    );
    insert_row_via_transformer(
        &conn,
        &hlc,
        "INSERT INTO items (id, name) VALUES ('i3', 'c')",
    );

    let mut wanted = HashSet::new();
    wanted.insert(r#"{"id":"i1"}"#.to_string());
    wanted.insert(r#"{"id":"i3"}"#.to_string());

    let changes = scan_table_for_local_changes(
        &conn,
        "items",
        None,
        &dev.to_string(),
        ScanFilters {
            row_pks: Some(&wanted),
            ..Default::default()
        },
    )
    .unwrap();
    let pks: HashSet<&str> = changes.iter().map(|c| c.row_pks.as_str()).collect();
    assert_eq!(pks.len(), 2);
    assert!(pks.contains(r#"{"id":"i1"}"#));
    assert!(pks.contains(r#"{"id":"i3"}"#));
    assert!(!pks.contains(r#"{"id":"i2"}"#));
}
