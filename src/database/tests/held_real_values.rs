//! A REAL value keeps every bit through the held-change store, so its
//! signature still verifies when the held group is retried (spec 003).

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use super::super::*;
use super::signed_apply::signed_by;
use super::{source, Fixture};
use crate::crdt::hlc::HlcService;
use crate::signature::TestSigner;
use crate::ColumnChange;

#[test]
fn a_held_real_value_applies_unchanged_once_its_signer_is_learned() {
    const READING: f64 = 0.9452706955539223;
    let signer = TestSigner::new("vault");
    let mut fx = Fixture::with_source(source(&[(
        "0001_readings",
        "CREATE TABLE readings (id TEXT PRIMARY KEY NOT NULL, amount REAL);",
    )]));
    fx.config.signature_provider = Arc::new(signer.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    let change = signed_by(
        "newcomer",
        ColumnChange {
            table_name: "readings".into(),
            row_pks: r#"{"id":"a"}"#.into(),
            column_name: "amount".into(),
            hlc_timestamp: HlcService::new_with_uuid(Uuid::new_v4())
                .new_timestamp()
                .unwrap()
                .to_string(),
            value: json!(READING),
            device_id: String::new(),
            sig: None,
            delivered_at: None,
        },
    );
    db.apply_remote_changes(vec![change]).unwrap();
    assert_eq!(db.held_groups().unwrap().len(), 1);

    signer.learn("newcomer");
    let outcome = db.retry_held().unwrap();

    assert_eq!(outcome.released.len(), 1, "{outcome:?}");
    let stored: f64 = db
        .read(|conn| Ok(conn.query_row("SELECT amount FROM readings", [], |row| row.get(0))?))
        .unwrap();
    assert_eq!(stored.to_bits(), READING.to_bits());
}
