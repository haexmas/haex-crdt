//! A batch with changes that do not verify: only their groups are refused
//! or held, the rest applies (spec 003, US2-1 to US2-6, FR-005 to FR-010).

use serde_json::json;
use uuid::Uuid;

use super::super::*;
use super::{signed, source, Fixture};
use crate::crdt::hlc::{hlc_origin, HlcService};
use crate::crdt::hold::{HeldReason, RefusalReason};
use crate::signature::{SignatureProvider, TestSigner};
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

/// HLCs of one foreign origin, oldest first.
fn peer_hlcs(count: usize) -> Vec<String> {
    let peer = HlcService::new_with_uuid(Uuid::new_v4());
    (0..count)
        .map(|_| peer.new_timestamp().unwrap().to_string())
        .collect()
}

fn unsigned(id: &str, hlc: &str) -> ColumnChange {
    ColumnChange {
        table_name: "items".into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: "title".into(),
        hlc_timestamp: hlc.into(),
        value: json!(format!("title {id}")),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    }
}

pub(super) fn signed_by(key: &str, change: ColumnChange) -> ColumnChange {
    let preimage = crate::crdt::apply::column_sig_preimage(&change);
    let sig = TestSigner::new(key).sign_column(&preimage).unwrap();
    ColumnChange {
        sig: Some(json!(super::hex(&sig))),
        ..change
    }
}

fn ids(db: &Database) -> Vec<String> {
    db.read(|conn| {
        Ok(conn
            .query_map("SELECT id FROM items ORDER BY id", [], |r| r.get(0))
            .map_err(crate::db::error::DatabaseError::from)?)
    })
    .unwrap()
}

#[test]
fn only_the_groups_that_do_not_verify_are_refused_or_held() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config).unwrap();
    let hlc = peer_hlcs(4);
    let origin = hlc_origin(&hlc[0]).unwrap();

    let mut altered = signed(unsigned("altered", &hlc[3]));
    altered.value = json!("changed in transit");
    let batch = vec![
        signed(unsigned("valid", &hlc[0])),
        signed_by("stranger", unsigned("stranger", &hlc[1])),
        unsigned("stripped", &hlc[2]),
        altered,
    ];

    let outcome = db.apply_remote_changes(batch).unwrap();

    // US2-1: the valid group applies.
    assert_eq!(ids(&db), vec!["valid".to_string()]);
    // US2-2: the stripped and the altered group are refused, named by their
    // change's index.
    let refused: Vec<(String, RefusalReason)> = outcome
        .groups
        .refused
        .iter()
        .map(|r| (r.hlc.clone(), r.reason))
        .collect();
    assert_eq!(
        refused,
        vec![
            (hlc[2].clone(), RefusalReason::Signature { change: Some(2) }),
            (hlc[3].clone(), RefusalReason::Signature { change: Some(3) }),
        ]
    );
    assert_eq!(outcome.report.refused_signature, 2);
    assert_eq!(outcome.report.refused, 0);
    // US2-4: the unknown signer's group is held.
    let held = db.held_groups().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].hlc, hlc[1]);
    assert_eq!(held[0].reason, HeldReason::UnknownSigner);
    // US2-6: refused signatures cannot authenticate a delivery frontier.
    assert!(!db.progress().unwrap().contains_key(&origin));
    assert!(!db.begin_pull().unwrap().contains_key(&origin));
}
