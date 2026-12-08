//! Method delegates on `Database` — `apply_remote_changes`,
//! `scan_table_for_local_changes`, `cleanup_deleted_rows`.

use serde_json::json;

use super::super::*;
use super::{source, Fixture};
use crate::crdt::cleanup::RetentionPolicy;
use crate::crdt::scanner::ColumnChange;
use crate::db::error::DatabaseError;
use crate::error::Error;

#[test]
fn store_apply_remote_changes_uses_the_configured_signature_provider() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
    )]));
    let db = Database::open(fx.config).unwrap();
    let hlc = "9999999999999999/abcdef0000000000000000000000";
    let changes = vec![super::signed(ColumnChange {
        table_name: "items".to_string(),
        row_pks: r#"{"id":"r1"}"#.to_string(),
        column_name: "body".to_string(),
        hlc_timestamp: hlc.to_string(),
        value: json!("hello"),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })];
    let report = db.apply_remote_changes(changes).unwrap();
    assert_eq!(report.report.applied, 1);
}

#[test]
fn store_apply_remote_value_over_limit_is_a_typed_error() {
    let mut fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
    )]));
    fx.config.max_value_bytes = 100_000;
    let db = Database::open(fx.config).unwrap();

    let err = db
        .apply_remote_changes(vec![super::signed(ColumnChange {
            table_name: "items".to_string(),
            row_pks: r#"{"id":"r1"}"#.to_string(),
            column_name: "body".to_string(),
            hlc_timestamp: "9999999999999999/abcdef0000000000000000000000".to_string(),
            value: json!("x".repeat(200_000)),
            device_id: String::new(),
            sig: None,
            delivered_at: None,
        })])
        .unwrap_err();

    assert!(
        matches!(err, Error::Database(DatabaseError::ValueTooLarge { .. })),
        "got {err:?}"
    );
}

#[test]
fn store_scan_after_apply_returns_the_applied_change() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
    )]));
    let db = Database::open(fx.config.clone()).unwrap();

    // Apply a change whose HLC comes from a foreign node id — the scanner
    // is then invoked without the ping-pong origin filter, so it must
    // return the applied row regardless of author.
    let foreign_hlc = "9999999999999999/deadbeefdeadbeefdeadbeefdeadbe";
    db.apply_remote_changes(vec![super::signed(ColumnChange {
        table_name: "items".to_string(),
        row_pks: r#"{"id":"r1"}"#.to_string(),
        column_name: "body".to_string(),
        hlc_timestamp: foreign_hlc.to_string(),
        value: json!("v"),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })])
    .unwrap();

    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    assert!(
        changes.iter().any(|c| c.column_name == "body"),
        "scan must return the body change; got {changes:?}"
    );
    // Sanity: the origin_node filter for our own device must drop the row
    // (author was the foreign node) — proves the filter is wired.
    let node = fx.device;
    let self_only = db
        .scan_table_for_local_changes(
            "items",
            None,
            ScanFilters {
                origin_node: Some(node),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        self_only.is_empty(),
        "foreign-authored change must be filtered out; got {self_only:?}",
    );
}

#[test]
fn store_cleanup_delegate_reports_zero_pruned_on_empty_log() {
    let fx = Fixture::new();
    let db = Database::open(fx.config).unwrap();
    let report = db
        .cleanup_deleted_rows(RetentionPolicy::All, |_, _| Ok(()))
        .unwrap();
    assert_eq!(report.rows_deleted, 0);
}

#[test]
fn store_scan_forwards_the_column_eq_filter() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, bucket TEXT, body TEXT);",
    )]));
    let db = Database::open(fx.config).unwrap();

    // Two rows in different buckets. Applied with a foreign HLC so the scan
    // sees both without an origin filter.
    let hlc = "9999999999999999/deadbeefdeadbeefdeadbeefdeadbe";
    let remote = |pk: &str, column: &str, value: &str| {
        super::signed(ColumnChange {
            table_name: "items".to_string(),
            row_pks: format!(r#"{{"id":"{pk}"}}"#),
            column_name: column.to_string(),
            hlc_timestamp: hlc.to_string(),
            value: json!(value),
            device_id: String::new(),
            sig: None,
            delivered_at: None,
        })
    };
    db.apply_remote_changes(vec![
        remote("r1", "bucket", "b1"),
        remote("r1", "body", "one"),
        remote("r2", "bucket", "b2"),
        remote("r2", "body", "two"),
    ])
    .unwrap();

    // The facade must forward `column_eq`, not just the two filters it
    // carried before: this restriction is only expressible in the SQL
    // WHERE clause, so a forward that dropped the field would silently
    // return both rows.
    let only_b1 = db
        .scan_table_for_local_changes(
            "items",
            None,
            ScanFilters {
                column_eq: Some(("bucket", "b1")),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        !only_b1.is_empty(),
        "the b1 row's changes must survive the filter"
    );
    for change in &only_b1 {
        assert_eq!(
            change.row_pks, r#"{"id":"r1"}"#,
            "only the b1 row may be scanned; got {only_b1:?}"
        );
    }
}
