//! The statement journal: a failed statement leaves the pending columns as
//! it found them (spec 006, US2).

use rusqlite::types::ValueRef;

use crate::crdt::sign::pending::{PendingColumn, SigningState};
use crate::db::connection_context::ConnectionContext;

fn stamp(state: &mut SigningState, id: &str, column: &str, hlc: &str) {
    let pk = [("id", ValueRef::Text(id.as_bytes()))];
    state.record_stamp("items", column, Some(hlc), &pk).unwrap();
}

/// A deferred state with rows `a` (title, body) and `b` (title), all under
/// HLC `1/x`.
fn pending() -> SigningState {
    let mut state = SigningState::default();
    state.defer();
    stamp(&mut state, "a", "title", "1/x");
    stamp(&mut state, "a", "body", "1/x");
    stamp(&mut state, "b", "title", "1/x");
    state
}

#[test]
fn a_failed_statement_takes_back_new_rows_new_columns_and_a_cleared_hlc() {
    let mut state = pending();
    let before = state.clone();

    state.begin_statement();
    stamp(&mut state, "c", "title", "1/x");
    stamp(&mut state, "a", "tags", "1/x");
    stamp(&mut state, "b", "body", "2/x");
    stamp(&mut state, "d", "title", "1/x");
    stamp(&mut state, "a", "title", "1/x");
    state.undo_statement();

    assert_eq!(state, before);
}

#[test]
fn a_successful_statement_keeps_what_it_stamped() {
    let mut state = pending();
    state.begin_statement();
    stamp(&mut state, "a", "tags", "2/x");
    stamp(&mut state, "c", "title", "2/x");
    state.end_statement();
    // Nothing is left to undo once the statement ended.
    state.undo_statement();

    let rows = state.take();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].columns, ["title", "body", "tags"]);
    assert_eq!(rows[0].hlc, None);
    assert_eq!(rows[2].row_key, r#"{"id":"c"}"#);
}

#[test]
fn a_statement_that_fails_before_stamping_changes_nothing() {
    let mut state = pending();
    let before = state.clone();
    state.begin_statement();
    state.undo_statement();
    assert_eq!(state, before);
}

#[test]
fn each_failure_takes_back_only_its_own_statement() {
    let mut state = pending();

    state.begin_statement();
    stamp(&mut state, "c", "title", "1/x");
    state.undo_statement();

    state.begin_statement();
    stamp(&mut state, "a", "tags", "1/x");
    state.end_statement();
    let after_success = state.clone();

    state.begin_statement();
    stamp(&mut state, "a", "notes", "2/x");
    stamp(&mut state, "e", "title", "2/x");
    state.undo_statement();
    assert_eq!(state, after_success);

    state.begin_statement();
    stamp(&mut state, "b", "body", "3/x");
    state.undo_statement();
    assert_eq!(state, after_success);

    let rows = state.take();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].columns, ["title", "body", "tags"]);
    assert_eq!(rows[0].hlc.as_deref(), Some("1/x"));
}

#[test]
fn a_column_recorded_by_its_row_key_is_taken_back_too() {
    let mut state = pending();
    let before = state.clone();
    state.begin_statement();
    state.record(PendingColumn {
        table: "items".into(),
        row_key: r#"{"id":"a"}"#.into(),
        column: "tags".into(),
    });
    state.undo_statement();
    assert_eq!(state, before);
}

#[test]
fn renumbering_the_rows_ends_the_journal() {
    for renumber in [
        |s: &mut SigningState| s.rename_table("items", "things"),
        |s: &mut SigningState| s.retain_tables(|_| true),
        |s: &mut SigningState| drop(s.take()),
        |s: &mut SigningState| s.clear(),
    ] {
        let mut state = pending();
        state.begin_statement();
        stamp(&mut state, "c", "title", "1/x");
        renumber(&mut state);
        let after = state.clone();
        state.undo_statement();
        assert_eq!(state, after, "nothing is undone after renumbering");
    }
}

#[test]
fn the_context_undoes_a_statement_and_records_nothing_when_immediate() {
    let ctx = ConnectionContext::new();
    let pk = [("id", ValueRef::Text(b"a"))];

    ctx.begin_statement_signing();
    assert!(!ctx
        .record_stamp_if_deferred("items", "title", Some("1/x"), &pk)
        .unwrap());
    ctx.undo_statement_signing();
    assert!(!ctx.has_pending_signatures());

    let _signing = ctx.defer_signing();
    ctx.begin_statement_signing();
    assert!(ctx
        .record_stamp_if_deferred("items", "title", Some("1/x"), &pk)
        .unwrap());
    ctx.undo_statement_signing();
    assert!(!ctx.has_pending_signatures(), "the failed stamp is gone");

    ctx.begin_statement_signing();
    ctx.record_stamp_if_deferred("items", "title", Some("1/x"), &pk)
        .unwrap();
    ctx.end_statement_signing();
    assert!(ctx.has_pending_signatures(), "the successful stamp stays");
}
