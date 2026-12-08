//! The clock moves past the delivery stamp of every group it accepts, so a
//! delete made after a resend orders after that resend's stamp (FR-021).

use std::time::Duration;

use serde_json::json;

use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture, resign};
use crate::crdt::apply::{apply_remote_changes, SignatureApplyPolicy};
use crate::crdt::hlc::hlc_is_newer;
use crate::signature::TestSigner;

const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";

fn resend(delivered_at: &str) -> crate::ColumnChange {
    let mut resend = change("items", "r1", "body", HLC2, json!("theirs"));
    resend.delivered_at = Some(delivered_at.to_string());
    resign(resend)
}

#[test]
fn a_written_resend_moves_the_clock_past_its_delivery_stamp() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let delivered = hlc_ahead_of_now(&hlc, Duration::from_secs(60));

    let report = apply_remote_changes(
        &mut conn,
        vec![resend(&delivered)],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();

    assert_eq!(report.report.applied, 1);
    let next = hlc.new_timestamp().unwrap().to_string();
    assert!(hlc_is_newer(&next, &delivered), "{next} vs {delivered}");
}

#[test]
fn a_resend_that_changes_nothing_still_moves_the_clock() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let signer = TestSigner::new("local");
    let mut policy = SignatureApplyPolicy::new(&signer);
    apply_remote_changes(
        &mut conn,
        vec![change("items", "r1", "body", HLC2, json!("theirs"))],
        &hlc,
        &mut policy,
    )
    .unwrap();
    let delivered = hlc_ahead_of_now(&hlc, Duration::from_secs(60));

    let report =
        apply_remote_changes(&mut conn, vec![resend(&delivered)], &hlc, &mut policy).unwrap();

    assert_eq!(
        report.report.applied, 0,
        "the store already holds the value"
    );
    let next = hlc.new_timestamp().unwrap().to_string();
    assert!(hlc_is_newer(&next, &delivered), "{next} vs {delivered}");
}

#[test]
fn a_refused_resend_leaves_the_clock_where_it_was() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let delivered = hlc_ahead_of_now(&hlc, Duration::from_secs(60));
    // A peer may never set the primary key: the core refuses the change.
    let mut refused = change("items", "r1", "id", HLC2, json!("other"));
    refused.delivered_at = Some(delivered.clone());

    apply_remote_changes(
        &mut conn,
        vec![resign(refused)],
        &hlc,
        &mut SignatureApplyPolicy::new(&TestSigner::new("local")),
    )
    .unwrap();

    let next = hlc.new_timestamp().unwrap().to_string();
    assert!(!hlc_is_newer(&next, &delivered), "{next} vs {delivered}");
}
