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
    assert_eq!(state.take().len(), 2);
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
    assert!(!ctx.signing_deferred());
    {
        let _signing = ctx.defer_signing();
        assert!(ctx.signing_deferred());
        ctx.record_pending(column("title"));
    }
    assert!(!ctx.signing_deferred());
    assert!(!ctx.has_pending_signatures());
}
