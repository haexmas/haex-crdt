//! A large batch with a few groups that do not verify: exactly those are
//! refused, in one call (spec 003, SC-002).

use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;

use super::super::*;
use super::{signed, source, Fixture};
use crate::crdt::hlc::HlcService;
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

#[test]
fn ten_invalid_groups_among_a_thousand_refuse_only_themselves() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();
    let peer = HlcService::new_with_uuid(Uuid::new_v4());
    let invalid: BTreeSet<usize> = (0..10).map(|i| i * 97 + 13).collect();

    let batch: Vec<ColumnChange> = (0..1000)
        .map(|i| {
            let mut change = signed(ColumnChange {
                table_name: "items".into(),
                row_pks: format!(r#"{{"id":"r{i}"}}"#),
                column_name: "title".into(),
                hlc_timestamp: peer.new_timestamp().unwrap().to_string(),
                value: json!(i),
                device_id: String::new(),
                sig: None,
                delivered_at: None,
            });
            if invalid.contains(&i) {
                change.value = json!("forged");
            }
            change
        })
        .collect();

    let outcome = db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.report.applied, 990);
    assert_eq!(outcome.report.refused_signature, 10);
    let refused: BTreeSet<usize> = outcome
        .groups
        .refused
        .iter()
        .filter_map(|r| match r.reason {
            crate::RefusalReason::Signature { change } => change,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(refused, invalid);
}
