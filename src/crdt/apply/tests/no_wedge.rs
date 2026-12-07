//! Inputs a peer produces legitimately must not abort every retry of a batch
//! under `SignatureApplyPolicy`: they are skipped and recorded, and the rest
//! of the batch lands. That includes a constraint an UPDATE violates.

use serde_json::json;

use super::{change, create_crdt_table, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, ConstraintKind, ConstraintViolation, RowWriteKind, SignatureApplyPolicy,
    SkipReason,
};
use crate::signature::NoopSignatureProvider;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";

#[test]
fn a_partial_row_that_cannot_be_inserted_is_skipped() {
    let (mut conn, hlc, _dev) = make_fixture();
    // A peer edited only `note` of a row this device no longer has; `title`
    // is NOT NULL without a default, so the row cannot be recreated.
    create_crdt_table(&conn, "items", "title TEXT NOT NULL, note TEXT");
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("items", "gone", "note", HLC1, json!("edit")),
            change("items", "other", "title", HLC1, json!("t")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&NoopSignatureProvider),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 1);
    let skipped = outcome
        .skipped
        .iter()
        .find(|s| s.input_index == 0)
        .expect("the partial row must be recorded");
    assert_eq!(
        skipped.reason,
        SkipReason::Constraint(ConstraintViolation {
            write: RowWriteKind::Insert,
            kind: ConstraintKind::NotNull,
        })
    );
}

#[test]
fn a_value_that_does_not_decode_skips_only_its_column() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "data BLOB, title TEXT");
    let outcome = apply_remote_changes(
        &mut conn,
        vec![
            change("items", "r1", "data", HLC1, json!({"$blob_hex": "zz"})),
            change("items", "r1", "title", HLC1, json!("t")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&NoopSignatureProvider),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 1);
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(outcome.skipped[0].input_index, 0);
    assert_eq!(outcome.skipped[0].reason, SkipReason::Policy);
}

#[test]
fn an_update_that_violates_a_unique_constraint_is_skipped() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "email TEXT UNIQUE");
    let mut policy = SignatureApplyPolicy::new(&NoopSignatureProvider);
    apply_remote_changes(
        &mut conn,
        vec![
            change("items", "a", "email", HLC1, json!("x@example.org")),
            change("items", "b", "email", HLC1, json!("y@example.org")),
        ],
        &hlc,
        &mut policy,
    )
    .unwrap();

    // Two devices claimed the same value concurrently.
    let outcome = apply_remote_changes(
        &mut conn,
        vec![change("items", "b", "email", HLC2, json!("x@example.org"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 0);
    assert_eq!(outcome.report.skipped_constraint, 1);
    assert_eq!(
        outcome.skipped[0].reason,
        SkipReason::Constraint(ConstraintViolation {
            write: RowWriteKind::Update,
            kind: ConstraintKind::Unique,
        })
    );
}
