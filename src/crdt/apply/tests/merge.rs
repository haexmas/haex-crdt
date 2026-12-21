//! Rows that collide on a merge index merge whatever their claims' HLCs
//! (the key decides, spec 011 research R3). A received merge's delete that
//! finds the merged row here moves it into its survivor first, each moved
//! cell keeping its HLC and signed by this store. A policy without a local
//! signer merges nothing: a collision goes to its `on_constraint`, and a
//! merge's delete deletes as any delete.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::{json, Map, Value as JsonValue};

use super::unique_signer::{collide, WithoutLocalSigner};
use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, column_sig_preimage_from_parts, ApplyPolicy, ConstraintDecision,
    ConstraintKind, LocalWriteKind, RowDecision, RowInput, RowWrite, SignatureApplyPolicy,
};
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, CONFLICTS_TABLE, DELETED_ROWS_TABLE, MERGED_INTO_COLUMN,
};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::HeldReason;
use crate::crdt::scanner::ColumnChange;
use crate::signature::{SignatureProvider, TestSigner, Verdict};

fn peer_hlc(hlc: &HlcService, minutes: u64) -> String {
    let own = hlc_ahead_of_now(hlc, Duration::from_secs(minutes * 60));
    let (time, _) = own.split_once('/').unwrap();
    format!("{time}/abcdef0000000000000000000000")
}

fn items(conn: &Connection) {
    create_crdt_table(conn, "items", "email TEXT NOT NULL, name TEXT");
    conn.execute_batch("CREATE UNIQUE INDEX items_email_merge ON items (email)")
        .unwrap();
}

/// `(id, email, name)` of every row.
fn rows(conn: &Connection) -> Vec<(String, String, Option<String>)> {
    let mut stmt = conn
        .prepare("SELECT id, email, name FROM items ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// A merge's delete of row `merged` of `items`, naming `survivor`.
fn merge_delete(merged: &str, survivor: &str, hlc: &str) -> Vec<ColumnChange> {
    [
        ("table_name", json!("items")),
        ("row_pks", json!(format!(r#"{{"id":"{merged}"}}"#))),
        (
            MERGED_INTO_COLUMN,
            json!(format!(r#"{{"id":"{survivor}"}}"#)),
        ),
    ]
    .into_iter()
    .map(|(column, value)| change(DELETED_ROWS_TABLE, "merge-1", column, hlc, value))
    .collect()
}

/// `(row_pks, merged_into)` of every merge's delete in the log.
fn merge_deletes(conn: &Connection) -> Vec<(String, String)> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT row_pks, {MERGED_INTO_COLUMN} FROM {DELETED_ROWS_TABLE} \
             WHERE {MERGED_INTO_COLUMN} IS NOT NULL"
        ))
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn claims_with_equal_hlcs_merge_into_the_smaller_key() {
    let (mut conn, hlc, _) = make_fixture();
    items(&conn);
    let signer = TestSigner::new("local");
    let mut policy = SignatureApplyPolicy::new(&signer);
    let claim = peer_hlc(&hlc, 1);
    apply_remote_changes(
        &mut conn,
        vec![change("items", "b", "email", &claim, json!("x"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    let outcome = apply_remote_changes(
        &mut conn,
        vec![change("items", "a", "email", &claim, json!("x"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    assert_eq!(outcome.report.merged, 1);
    assert_eq!(outcome.report.held, 0, "{outcome:?}");
    assert_eq!(rows(&conn), [("a".into(), "x".into(), None)]);
    assert_eq!(count(&conn, CONFLICTS_TABLE), 0);
    assert_eq!(
        merge_deletes(&conn),
        [(r#"{"id":"b"}"#.into(), r#"{"id":"a"}"#.into())]
    );
}

/// A store holding `a` and `b` with distinct emails; `b`'s name is newer.
fn two_rows(conn: &mut Connection, hlc: &HlcService) -> String {
    items(conn);
    let (older, newer) = (peer_hlc(hlc, 1), peer_hlc(hlc, 2));
    let signer = TestSigner::new("local");
    apply_remote_changes(
        conn,
        vec![
            change("items", "a", "email", &older, json!("x")),
            change("items", "a", "name", &older, json!("Ann")),
            change("items", "b", "email", &newer, json!("y")),
            change("items", "b", "name", &newer, json!("Bob")),
        ],
        hlc,
        &mut SignatureApplyPolicy::new(&signer),
    )
    .unwrap();
    newer
}

#[test]
fn a_received_merges_delete_moves_newer_cells_keeping_their_hlc_signed_by_this_store() {
    let (mut conn, hlc, _) = make_fixture();
    let newer = two_rows(&mut conn, &hlc);
    let signer = TestSigner::new("local");

    let outcome = apply_remote_changes(
        &mut conn,
        merge_delete("b", "a", &peer_hlc(&hlc, 3)),
        &hlc,
        &mut SignatureApplyPolicy::new(&signer),
    )
    .unwrap();

    assert_eq!(outcome.report.held, 0, "{outcome:?}");
    assert_eq!(outcome.report.merged, 1, "the delete found `b` here");
    assert_eq!(rows(&conn), [("a".into(), "y".into(), Some("Bob".into()))]);
    let (hlcs, sigs): (String, String) = conn
        .query_row(
            &format!("SELECT {COLUMN_HLCS_COLUMN}, {COLUMN_SIGS_COLUMN} FROM items"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let hlcs: Map<String, JsonValue> = serde_json::from_str(&hlcs).unwrap();
    let sigs: Map<String, JsonValue> = serde_json::from_str(&sigs).unwrap();
    assert_eq!(hlcs["name"], json!(newer), "the moved cell keeps its HLC");
    let preimage =
        column_sig_preimage_from_parts("items", r#"{"id":"a"}"#, "name", &newer, &json!("Bob"));
    assert_eq!(
        signer.verify_column(&preimage, &sigs["name"]),
        Verdict::Valid
    );
}

#[test]
fn a_policy_without_a_local_signer_merges_nothing() {
    let (mut conn, hlc, _) = make_fixture();
    two_rows(&mut conn, &hlc);
    let signer = TestSigner::new("local");
    let mut policy = WithoutLocalSigner(SignatureApplyPolicy::new(&signer));

    let collision = apply_remote_changes(
        &mut conn,
        vec![change(
            "items",
            "c",
            "email",
            &peer_hlc(&hlc, 3),
            json!("x"),
        )],
        &hlc,
        &mut policy,
    )
    .unwrap();
    let delete = apply_remote_changes(
        &mut conn,
        merge_delete("b", "a", &peer_hlc(&hlc, 4)),
        &hlc,
        &mut policy,
    )
    .unwrap();

    assert_eq!(collision.report.held, 1);
    assert_eq!(
        collision.groups.held[0].reason,
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Unique,
        }
    );
    assert_eq!(delete.report.merged, 0);
    assert_eq!(
        rows(&conn),
        [("a".into(), "x".into(), Some("Ann".into()))],
        "the delete removed `b` without moving its cells"
    );
}

struct RestrictedPolicy<'a> {
    inner: SignatureApplyPolicy<'a>,
    merge_until_write: bool,
}

impl ApplyPolicy for RestrictedPolicy<'_> {
    fn preflight(&mut self, changes: &crate::signature::RemoteChanges) -> crate::Result<()> {
        ApplyPolicy::preflight(&mut self.inner, changes)
    }

    fn verdicts(
        &mut self,
        changes: &crate::signature::RemoteChanges,
    ) -> crate::Result<Vec<Verdict>> {
        ApplyPolicy::verdicts(&mut self.inner, changes)
    }

    fn prepare_row(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        row: RowInput<'_>,
    ) -> crate::Result<RowDecision> {
        ApplyPolicy::prepare_row(&mut self.inner, tx, row)
    }

    fn on_constraint(
        &mut self,
        _tx: &rusqlite::Transaction<'_>,
        attempted: RowWrite<'_>,
        _violation: crate::crdt::apply::ConstraintViolation,
        _error: &rusqlite::Error,
    ) -> crate::Result<ConstraintDecision> {
        // The rejected write still owns its original values. A policy
        // must never see a clear it did not authorize as attempted input.
        assert!(attempted
            .columns
            .iter()
            .all(|c| *c.value != rusqlite::types::Value::Null));
        Ok(ConstraintDecision::Hold)
    }

    fn after_row(
        &mut self,
        _tx: &rusqlite::Transaction<'_>,
        _row: RowWrite<'_>,
    ) -> crate::Result<()> {
        self.merge_until_write = false;
        Ok(())
    }

    fn local_signer(&self, kind: LocalWriteKind) -> Option<&dyn SignatureProvider> {
        match kind {
            LocalWriteKind::UniqueClear => self.inner.local_signer(kind),
            LocalWriteKind::Merge if self.merge_until_write => self.inner.local_signer(kind),
            _ => None,
        }
    }
}

#[test]
fn a_row_scoped_policy_must_opt_in_before_core_merges_an_admitted_row() {
    let (mut conn, hlc, _) = make_fixture();
    two_rows(&mut conn, &hlc);
    let signer = TestSigner::new("local");
    let outcome = apply_remote_changes(
        &mut conn,
        vec![change(
            "items",
            "c",
            "email",
            &peer_hlc(&hlc, 3),
            json!("x"),
        )],
        &hlc,
        &mut RestrictedPolicy {
            inner: SignatureApplyPolicy::new(&signer),
            merge_until_write: false,
        },
    )
    .unwrap();

    assert_eq!(outcome.report.merged, 0);
    assert_eq!(outcome.report.held, 1);
    assert_eq!(rows(&conn).len(), 2);
}

#[test]
fn a_local_signer_alone_cannot_clear_a_different_rows_claim() {
    let (mut conn, hlc, _) = make_fixture();
    create_crdt_table(&conn, "items", "email TEXT UNIQUE, name TEXT UNIQUE");
    let signer = TestSigner::new("local");
    let mut policy = RestrictedPolicy {
        inner: SignatureApplyPolicy::new(&signer),
        merge_until_write: false,
    };
    let middle = peer_hlc(&hlc, 2);
    apply_remote_changes(
        &mut conn,
        vec![
            change("items", "a", "email", &peer_hlc(&hlc, 1), json!("x")),
            change("items", "a", "name", &peer_hlc(&hlc, 3), json!("Ann")),
        ],
        &hlc,
        &mut policy,
    )
    .unwrap();
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("items", "b", "email", &middle, json!("x")),
            change("items", "b", "name", &middle, json!("Ann")),
        ],
        &hlc,
        &mut policy,
    )
    .unwrap();
    assert_eq!(outcome.report.held, 2);
    assert_eq!(outcome.report.unique_cleared, 0);
    assert_eq!(rows(&conn), [("a".into(), "x".into(), Some("Ann".into()))]);
    assert_eq!(count(&conn, CONFLICTS_TABLE), 0);
}

#[test]
fn a_row_scoped_signer_can_resolve_an_ordinary_claim() {
    let (mut conn, hlc, _) = make_fixture();
    let signer = TestSigner::new("local");
    let mut policy = RestrictedPolicy {
        inner: SignatureApplyPolicy::new(&signer),
        merge_until_write: false,
    };
    let (outcome, _) = collide(&mut conn, &hlc, &mut policy);
    assert_eq!(outcome.report.unique_cleared, 1);
    assert_eq!(count(&conn, CONFLICTS_TABLE), 1);
}

#[test]
fn withdrawing_the_merge_signer_after_a_write_rolls_back_the_batch() {
    let (mut conn, hlc, _) = make_fixture();
    two_rows(&mut conn, &hlc);
    let before = rows(&conn);
    let signer = TestSigner::new("local");
    let mut policy = RestrictedPolicy {
        inner: SignatureApplyPolicy::new(&signer),
        merge_until_write: true,
    };
    let stamp = peer_hlc(&hlc, 3);
    let error = apply_remote_changes(
        &mut conn,
        vec![
            change("items", "c", "email", &stamp, json!("x")),
            change("items", "c", "name", &stamp, json!("Chris")),
        ],
        &hlc,
        &mut policy,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("withdrew its local signer"),
        "{error}"
    );
    assert_eq!(rows(&conn), before);
    assert!(merge_deletes(&conn).is_empty());
}
