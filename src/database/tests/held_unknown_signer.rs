//! Cells of an unknown signer beside a held group of a trusted one (spec
//! 014, US5): they do not join it, they are requested again, and the trusted
//! cells of the same delivery are kept.

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use super::held_support::{assert_accounted, store_with, GrowingSource, Store};
use super::signed_apply::signed_by;
use crate::crdt::hlc::{hlc_is_newer, hlc_origin, HlcService};
use crate::signature::TestSigner;
use crate::{ColumnChange, HeldReason, RefusalReason};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const NOTE: (&str, &str) = ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;");

fn cell(row: &str, column: &str, hlc: &str) -> ColumnChange {
    ColumnChange {
        table_name: "items".into(),
        row_pks: json!({ "id": row }).to_string(),
        column_name: column.into(),
        hlc_timestamp: hlc.into(),
        value: json!(format!("{row}-{column}")),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    }
}

struct Scene {
    signer: TestSigner,
    source: Arc<GrowingSource>,
    store: Store,
    /// Two HLCs of one peer.
    hlcs: [String; 2],
}

/// A store that waits for column `note`.
fn scene() -> Scene {
    let signer = TestSigner::new("vault");
    let source = GrowingSource::with(&[ITEMS]);
    let provider = signer.clone();
    let store = store_with(source.clone(), |config| {
        config.signature_provider = Arc::new(provider);
    });
    let peer = HlcService::new_with_uuid(Uuid::new_v4());
    let hlcs = [(); 2].map(|()| peer.new_timestamp().unwrap().to_string());
    Scene {
        signer,
        source,
        store,
        hlcs,
    }
}

impl Scene {
    fn trusted(&self, row: &str, column: &str) -> ColumnChange {
        signed_by("vault", cell(row, column, &self.hlcs[0]))
    }

    fn strange(&self, row: &str, column: &str) -> ColumnChange {
        signed_by("stranger", cell(row, column, &self.hlcs[0]))
    }

    /// Holds title and note of row `a`, both trusted.
    fn hold_trusted(&self) {
        let batch = vec![self.trusted("a", "title"), self.trusted("a", "note")];
        self.store.db.apply_remote_changes(batch).unwrap();
        assert_eq!(self.store.held().len(), 1);
    }

    fn add_note(&self) {
        self.source.add(NOTE.0, NOTE.1);
        self.store.db.apply_migrations().unwrap();
    }

    fn row(&self, id: &str) -> Option<String> {
        self.store.text(&format!(
            "SELECT (SELECT coalesce(title, '') || '|' || coalesce(body, '') FROM items \
             WHERE id = '{id}')"
        ))
    }
}

#[test]
fn trusted_cells_join_the_held_group_and_the_unknown_ones_do_not() {
    let s = scene();
    s.hold_trusted();
    let batch = vec![s.trusted("a", "body"), s.strange("b", "title")];

    let outcome = s.store.db.apply_remote_changes(batch).unwrap();

    assert_accounted(&outcome, 2, 2);
    assert_eq!(outcome.report.refused, 1);
    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::UnknownSigner
    );
    assert!(matches!(
        s.store.held()[0].reason,
        HeldReason::MissingColumn { .. }
    ));
    s.add_note();
    assert!(s.store.held().is_empty(), "the unknown cell delays nothing");
    assert_eq!(s.row("a").as_deref(), Some("a-title|a-body"));
    assert_eq!(s.row("b"), None);
}

#[test]
fn the_cell_left_out_is_requested_until_its_signer_is_known() {
    let s = scene();
    s.hold_trusted();
    let origin = hlc_origin(&s.hlcs[0]).unwrap();
    let batch = vec![
        s.strange("b", "title"),
        signed_by("vault", cell("c", "title", &s.hlcs[1])),
    ];
    s.store.db.apply_remote_changes(batch).unwrap();
    assert_eq!(
        s.row("c").as_deref(),
        Some("c-title|"),
        "a later write lands"
    );

    // The first pull is interrupted, the second repeats the request.
    for _ in 0..2 {
        let from = s.store.db.begin_pull().unwrap();
        assert!(from
            .get(&origin)
            .is_none_or(|from| hlc_is_newer(&s.hlcs[0], from)));
    }
    s.signer.learn("stranger");
    let whole = vec![
        s.trusted("a", "title"),
        s.trusted("a", "note"),
        s.strange("b", "title"),
        signed_by("vault", cell("c", "title", &s.hlcs[1])),
    ];
    s.store.db.apply_remote_changes(whole).unwrap();
    s.add_note();
    assert_eq!(s.row("b").as_deref(), Some("b-title|"));

    let served = [(origin, s.hlcs[1].clone())].into_iter().collect();
    s.store.db.finish_pull(&served).unwrap();
    let from = s.store.db.begin_pull().unwrap();
    assert_eq!(from.get(&origin), Some(&s.hlcs[1]), "nothing is missing");
}

#[test]
fn an_unknown_cell_that_turns_out_invalid_leaves_the_held_group() {
    let s = scene();
    s.hold_trusted();
    let batch = vec![s.trusted("a", "body"), s.strange("b", "title")];
    s.store.db.apply_remote_changes(batch).unwrap();

    s.signer.revoke("stranger");
    s.store.db.retry_held().unwrap();
    s.store
        .db
        .apply_remote_changes(vec![s.strange("b", "title")])
        .unwrap();

    assert_eq!(s.store.held().len(), 1);
    s.add_note();
    assert_eq!(s.row("a").as_deref(), Some("a-title|a-body"));
}

#[test]
fn trusted_cells_do_not_wait_when_the_unknown_one_came_first() {
    let s = scene();
    s.store
        .db
        .apply_remote_changes(vec![s.strange("b", "title")])
        .unwrap();
    assert_eq!(s.store.held()[0].reason, HeldReason::UnknownSigner);

    let outcome = s
        .store
        .db
        .apply_remote_changes(vec![s.trusted("a", "title"), s.trusted("a", "body")])
        .unwrap();

    assert_accounted(&outcome, 2, 1);
    assert_eq!(s.row("a").as_deref(), Some("a-title|a-body"));
    let origin = hlc_origin(&s.hlcs[0]).unwrap();
    let from = s.store.db.begin_pull().unwrap();
    assert!(from
        .get(&origin)
        .is_none_or(|from| hlc_is_newer(&s.hlcs[0], from)));
}

#[test]
fn unknown_cells_of_two_deliveries_are_not_mixed_and_none_is_lost() {
    let s = scene();
    let deliver = |changes| s.store.db.apply_remote_changes(changes).unwrap();
    deliver(vec![s.strange("a", "title")]);
    let outcome = deliver(vec![signed_by("other", cell("b", "title", &s.hlcs[0]))]);
    assert_accounted(&outcome, 1, 1);
    assert_eq!(outcome.report.refused, 1);

    // The held one is applied although the other never becomes known.
    s.signer.learn("stranger");
    s.store.db.retry_held().unwrap();
    assert_eq!(s.row("a").as_deref(), Some("a-title|"));
}

#[test]
fn a_mixed_delivery_with_nothing_held_waits_whole() {
    let s = scene();
    let batch = vec![s.trusted("a", "title"), s.strange("b", "title")];
    let outcome = s.store.db.apply_remote_changes(batch.clone()).unwrap();
    assert_eq!(outcome.report.held, 2);

    // The same delivery again changes nothing.
    let outcome = s.store.db.apply_remote_changes(batch).unwrap();
    assert_eq!(outcome.report.held, 2);
    assert!(outcome.groups.refused.is_empty());
    s.signer.learn("stranger");
    s.store.db.retry_held().unwrap();
    assert_eq!(s.row("a").as_deref(), Some("a-title|"));
    assert_eq!(s.row("b").as_deref(), Some("b-title|"));
}

#[test]
fn a_cell_left_out_with_its_held_copy_counts_once() {
    let s = scene();
    let deliver = |changes| s.store.db.apply_remote_changes(changes).unwrap();
    deliver(vec![s.strange("a", "title")]);
    let other = signed_by("other", cell("a", "title", &s.hlcs[0]));
    let outcome = deliver(vec![other, s.trusted("b", "title")]);
    assert_eq!((outcome.report.applied, outcome.report.refused), (1, 1));
    assert_accounted(&outcome, 2, 0);
}
