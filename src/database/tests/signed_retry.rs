//! A group held for an unknown signer applies once the provider learns the
//! signer, and is refused once it revokes it (spec 003, US2-3, US2-5,
//! FR-009).

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use super::super::*;
use super::signed_apply::signed_by;
use super::{source, Fixture};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::{HeldReason, RefusalReason};
use crate::signature::TestSigner;
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);

fn change(id: &str, hlc: &str) -> ColumnChange {
    ColumnChange {
        table_name: "items".into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: "title".into(),
        hlc_timestamp: hlc.into(),
        value: json!(id),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    }
}

/// A store whose provider is `signer`, and a change from a peer signing
/// with `key`.
fn setup(signer: &TestSigner, key: &str) -> (Fixture, Database, ColumnChange) {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    fx.config.signature_provider = Arc::new(signer.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    let hlc = HlcService::new_with_uuid(Uuid::new_v4())
        .new_timestamp()
        .unwrap()
        .to_string();
    (fx, db, signed_by(key, change("a", &hlc)))
}

fn rows(db: &Database) -> i64 {
    db.read(|conn| {
        Ok(conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .map_err(crate::db::error::DatabaseError::from)?)
    })
    .unwrap()
}

#[test]
fn a_held_group_applies_once_its_signer_is_learned() {
    let signer = TestSigner::new("vault");
    let (_fx, db, change) = setup(&signer, "newcomer");
    db.apply_remote_changes(vec![change]).unwrap();
    assert_eq!(
        db.held_groups().unwrap()[0].reason,
        HeldReason::UnknownSigner
    );

    signer.learn("newcomer");
    let outcome = db.retry_held().unwrap();

    assert_eq!(outcome.released.len(), 1);
    assert!(db.held_groups().unwrap().is_empty());
    assert_eq!(rows(&db), 1);
}

#[test]
fn a_held_group_is_refused_once_its_signer_is_revoked() {
    let signer = TestSigner::new("vault");
    let (_fx, db, change) = setup(&signer, "newcomer");
    db.apply_remote_changes(vec![change]).unwrap();

    signer.revoke("newcomer");
    let outcome = db.retry_held().unwrap();

    assert_eq!(outcome.refused.len(), 1);
    assert!(matches!(
        outcome.refused[0].reason,
        RefusalReason::Signature { .. }
    ));
    assert!(db.held_groups().unwrap().is_empty());
    assert_eq!(rows(&db), 0);
}

#[test]
fn a_revoked_signer_is_refused_in_a_new_batch() {
    let signer = TestSigner::new("vault");
    let member = signer.member("former");
    signer.revoke("former");
    let (_fx, db, change) = setup(&member, "former");

    let outcome = db.apply_remote_changes(vec![change]).unwrap();

    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { change: Some(0) }
    );
    assert!(db.held_groups().unwrap().is_empty());
    assert_eq!(rows(&db), 0);
}

fn title(db: &Database) -> Option<String> {
    db.read(|conn| {
        Ok(conn
            .query_row("SELECT title FROM items WHERE id = 'a'", [], |r| r.get(0))
            .map_err(crate::db::error::DatabaseError::from)?)
    })
    .unwrap()
}

#[test]
fn a_copy_that_does_not_verify_leaves_the_held_group_in_place() {
    let signer = TestSigner::new("vault");
    let (_fx, db, change) = setup(&signer, "newcomer");
    db.apply_remote_changes(vec![change.clone()]).unwrap();

    // The same delivery HLC, another value, no valid signature.
    let forged = ColumnChange {
        value: json!("forged"),
        ..change
    };
    let outcome = db.apply_remote_changes(vec![forged]).unwrap();

    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { change: Some(0) }
    );
    assert_eq!(db.held_groups().unwrap().len(), 1);
    signer.learn("newcomer");
    assert_eq!(db.retry_held().unwrap().released.len(), 1);
    assert_eq!(title(&db).as_deref(), Some("a"));
}

#[test]
fn a_copy_from_an_unknown_signer_does_not_replace_the_held_group() {
    let signer = TestSigner::new("vault");
    let (_fx, db, change) = setup(&signer, "newcomer");
    db.apply_remote_changes(vec![change.clone()]).unwrap();

    // The same delivery HLC, another value, signed by a stranger.
    let unsigned = ColumnChange {
        value: json!("forged"),
        sig: None,
        ..change
    };
    let outcome = db
        .apply_remote_changes(vec![signed_by("stranger", unsigned)])
        .unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    assert_eq!(db.held_groups().unwrap().len(), 1);
    signer.learn("newcomer");
    assert_eq!(db.retry_held().unwrap().released.len(), 1);
    assert_eq!(title(&db).as_deref(), Some("a"));
}

#[test]
fn a_partial_replay_rechecks_the_retained_signer_without_exposing_an_internal_index() {
    let signer = TestSigner::new("vault");
    let (_fx, db, pending) = setup(&signer, "newcomer");
    let other = signed_by("vault", change("b", &pending.hlc_timestamp));
    db.apply_remote_changes(vec![pending]).unwrap();
    signer.revoke("newcomer");
    let outcome = db.apply_remote_changes(vec![other]).unwrap();
    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { change: None }
    );
    assert_eq!(rows(&db), 0);
}

#[test]
fn trusted_cells_do_not_wait_for_held_ones_of_an_unknown_signer() {
    let signer = TestSigner::new("vault");
    let (_fx, db, pending) = setup(&signer, "newcomer");
    let other = signed_by("vault", change("b", &pending.hlc_timestamp));
    db.apply_remote_changes(vec![pending.clone()]).unwrap();
    let outcome = db.apply_remote_changes(vec![other]).unwrap();
    assert_eq!(rows(&db), 1);
    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::UnknownSigner,
        "the held cell gives way and is requested again"
    );
    signer.learn("newcomer");
    db.apply_remote_changes(vec![pending]).unwrap();
    assert_eq!(rows(&db), 2);
}
