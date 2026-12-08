//! The signing state of a transaction: modes and the pending set.

use crate::crdt::sign::pending::{PendingColumn, SigningState};
use crate::db::connection_context::ConnectionContext;

fn column(name: &str) -> PendingColumn {
    PendingColumn {
        table: "items".into(),
        row_key: r#"{"id":"a"}"#.into(),
        column: name.into(),
    }
}

#[test]
fn a_column_stamped_twice_is_pending_once() {
    let mut state = SigningState::default();
    state.defer();
    state.record(column("title"));
    state.record(column("title"));
    state.record(column("body"));
    let rows = state.take();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].columns, ["title", "body"]);
    assert!(!state.has_pending());
    assert!(state.is_deferred(), "taking keeps the mode");
}

#[test]
fn clearing_ends_the_mode_and_drops_what_is_pending() {
    let mut state = SigningState::default();
    state.defer();
    state.record(column("title"));
    state.clear();
    assert!(!state.is_deferred());
    assert!(!state.has_pending());
}

#[test]
fn signing_is_immediate_unless_deferred_and_the_guard_ends_deferral() {
    let ctx = ConnectionContext::new();
    let pk = [("id", rusqlite::types::ValueRef::Text(b"a"))];
    let stamp = || {
        ctx.record_stamp_if_deferred("items", "title", Some("1/x"), &pk)
            .unwrap()
    };
    assert!(!stamp(), "immediate: nothing is recorded");
    assert!(!ctx.has_pending_signatures());
    {
        let _signing = ctx.defer_signing();
        assert!(stamp());
        assert!(ctx.has_pending_signatures());
    }
    assert!(!stamp());
    assert!(!ctx.has_pending_signatures());
}

fn stamp(state: &mut SigningState, id: &str, column: &str, hlc: &str) {
    let pk = [("id", rusqlite::types::ValueRef::Text(id.as_bytes()))];
    state.record_stamp("items", column, Some(hlc), &pk).unwrap();
}

#[test]
fn a_row_stamped_by_a_trigger_is_kept_once_with_its_key_and_hlc() {
    let mut state = SigningState::default();
    state.defer();
    stamp(&mut state, "a", "title", "1/x");
    stamp(&mut state, "a", "body", "1/x");
    stamp(&mut state, "b", "title", "1/x");
    // A later statement of the transaction stamps row `a` again.
    stamp(&mut state, "a", "title", "1/x");

    let rows = state.take();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].row_key, r#"{"id":"a"}"#);
    assert_eq!(rows[0].columns, ["title", "body"]);
    assert_eq!(rows[0].hlc.as_deref(), Some("1/x"));
    assert_eq!(
        rows[0].pk,
        Some(vec![(
            "id".to_string(),
            rusqlite::types::Value::Text("a".into())
        )])
    );
    assert_eq!(rows[1].columns, ["title"]);
}

#[test]
fn columns_stamped_under_different_hlcs_read_theirs_at_commit() {
    let mut state = SigningState::default();
    state.defer();
    stamp(&mut state, "a", "title", "1/x");
    stamp(&mut state, "a", "body", "2/x");

    assert_eq!(state.take()[0].hlc, None);
}

#[test]
fn a_column_recorded_by_its_row_key_joins_the_row_a_trigger_stamped() {
    let mut state = SigningState::default();
    state.defer();
    stamp(&mut state, "a", "title", "1/x");
    state.record(column("body"));

    let rows = state.take();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].columns, ["title", "body"]);
    assert_eq!(rows[0].hlc, None, "the recorded column brings no HLC");
}
