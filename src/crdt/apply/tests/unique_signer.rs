//! The clear that ends a `UNIQUE` collision is a write of this store: it is
//! stamped just after the claims it decides between and signed with the
//! policy's local signer, so it verifies on every peer. A policy without a
//! local signer clears nothing; the collision goes to its `on_constraint`.

use std::time::Duration;

use rusqlite::{Connection, Transaction};
use serde_json::{json, Map, Value as JsonValue};

use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, column_sig_preimage_from_parts, ApplyPolicy, ConstraintDecision,
    ConstraintKind, ConstraintViolation, RowDecision, RowInput, RowWrite, SignatureApplyPolicy,
};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN};
use crate::crdt::hlc::{hlc_is_from_node, hlc_is_newer, HlcService};
use crate::crdt::hold::HeldReason;
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider, TestSigner, Verdict};
use crate::ApplyOutcome;

/// A peer's HLC `minutes` ahead of now: newer than anything the store has
/// persisted, well within the drift tolerance.
fn peer_hlc(hlc: &HlcService, minutes: u64) -> String {
    let own = hlc_ahead_of_now(hlc, Duration::from_secs(minutes * 60));
    let (time, _) = own.split_once('/').unwrap();
    format!("{time}/abcdef0000000000000000000000")
}

/// A store holding row `b` with `y`, and row `a` with the newer claim on
/// `x`. Then `b`'s older claim on `x` arrives. Returns the outcome and the
/// HLC of the newer claim.
fn collide(
    conn: &mut Connection,
    hlc: &HlcService,
    policy: &mut dyn ApplyPolicy,
) -> (ApplyOutcome, String) {
    let (first, older, newer) = (peer_hlc(hlc, 1), peer_hlc(hlc, 2), peer_hlc(hlc, 3));
    create_crdt_table(conn, "items", "email TEXT UNIQUE");
    apply_remote_changes(
        conn,
        vec![
            change("items", "b", "email", &first, json!("y")),
            change("items", "a", "email", &newer, json!("x")),
        ],
        hlc,
        policy,
    )
    .unwrap();
    let outcome = apply_remote_changes(
        conn,
        vec![change("items", "b", "email", &older, json!("x"))],
        hlc,
        policy,
    )
    .unwrap();
    (outcome, newer)
}

/// Row `b`'s email, its HLC and its signature.
fn stored_b(conn: &Connection) -> (JsonValue, String, JsonValue) {
    let (value, hlcs, sigs): (Option<String>, String, String) = conn
        .query_row(
            &format!(
                "SELECT email, {COLUMN_HLCS_COLUMN}, {COLUMN_SIGS_COLUMN} \
                 FROM items WHERE id = 'b'"
            ),
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let hlcs: Map<String, JsonValue> = serde_json::from_str(&hlcs).unwrap();
    let sigs: Map<String, JsonValue> = serde_json::from_str(&sigs).unwrap();
    (
        value.map_or(JsonValue::Null, JsonValue::String),
        hlcs["email"].as_str().unwrap().to_string(),
        sigs["email"].clone(),
    )
}

#[test]
fn the_clear_is_stamped_after_the_claims_and_signed_by_this_store() {
    let (mut conn, hlc, device) = make_fixture();
    let signer = TestSigner::new("local");
    let (outcome, newer) = collide(&mut conn, &hlc, &mut SignatureApplyPolicy::new(&signer));

    assert_eq!(outcome.report.unique_cleared, 1);
    let (value, stamp, sig) = stored_b(&conn);
    assert_eq!(value, JsonValue::Null);
    assert!(hlc_is_from_node(&stamp, &device), "stamped as this store");
    assert!(hlc_is_newer(&stamp, &newer), "newer than both claims");
    assert_eq!(
        stamp.split_once('/').unwrap().0.parse::<u64>().unwrap(),
        newer.split_once('/').unwrap().0.parse::<u64>().unwrap() + 1,
        "just after the claims, not at the wall clock"
    );
    let preimage =
        column_sig_preimage_from_parts("items", r#"{"id":"b"}"#, "email", &stamp, &value);
    assert_eq!(signer.verify_column(&preimage, &sig), Verdict::Valid);
}

#[test]
fn a_later_persisted_hlc_does_not_move_the_clear_past_unseen_claims() {
    let (mut conn, hlc, _) = make_fixture();
    let high_water = hlc_ahead_of_now(&hlc, Duration::from_secs(5 * 60));
    hlc.advance_past_remote(&high_water).unwrap();
    let tx = conn.transaction().unwrap();
    HlcService::persist_remote_timestamp(&tx, &high_water).unwrap();
    tx.commit().unwrap();

    let signer = TestSigner::new("local");
    let (outcome, newest_claim) = collide(&mut conn, &hlc, &mut SignatureApplyPolicy::new(&signer));

    assert_eq!(outcome.report.unique_cleared, 1);
    let (_, clear_stamp, _) = stored_b(&conn);
    let (claim_time, _) = newest_claim.split_once('/').unwrap();
    let (clear_time, _) = clear_stamp.split_once('/').unwrap();
    assert_eq!(
        clear_time.parse::<u64>().unwrap(),
        claim_time.parse::<u64>().unwrap() + 1
    );

    let delivery: String = conn
        .query_row(
            "SELECT delivered_at FROM haex_crdt_resend_no_sync WHERE table_name = 'items' AND row_pks = '{\"id\":\"b\"}' AND column_name = 'email'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(hlc_is_newer(&delivery, &high_water));
}

/// [`SignatureApplyPolicy`] without its local signer.
struct WithoutLocalSigner<'a>(SignatureApplyPolicy<'a>);

impl ApplyPolicy for WithoutLocalSigner<'_> {
    fn preflight(&mut self, changes: &RemoteChanges) -> Result<()> {
        self.0.preflight(changes)
    }

    fn verdicts(&mut self, changes: &RemoteChanges) -> Result<Vec<Verdict>> {
        self.0.verdicts(changes)
    }

    fn prepare_row(&mut self, tx: &Transaction<'_>, row: RowInput<'_>) -> Result<RowDecision> {
        self.0.prepare_row(tx, row)
    }

    fn on_constraint(
        &mut self,
        tx: &Transaction<'_>,
        attempted: RowWrite<'_>,
        violation: ConstraintViolation,
        error: &rusqlite::Error,
    ) -> Result<ConstraintDecision> {
        self.0.on_constraint(tx, attempted, violation, error)
    }
}

#[test]
fn a_policy_without_a_local_signer_holds_the_collision_instead_of_clearing_it() {
    let (mut conn, hlc, _device) = make_fixture();
    let signer = TestSigner::new("local");
    let mut policy = WithoutLocalSigner(SignatureApplyPolicy::new(&signer));
    let (outcome, _) = collide(&mut conn, &hlc, &mut policy);

    assert_eq!(outcome.report.unique_cleared, 0);
    assert_eq!(outcome.report.held, 1);
    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Unique,
        }
    );
    assert_eq!(stored_b(&conn).0, json!("y"));
}
