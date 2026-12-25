//! `on_constraint` sees the values the peer sent, also when a UNIQUE clear
//! was tried before the write was refused.

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::json;

use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, ApplyPolicy, ConstraintDecision, ConstraintViolation, LocalWriteKind,
    RowDecision, RowInput, RowWrite, SignatureApplyPolicy,
};
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider, TestSigner, Verdict};

struct Recording<'a> {
    inner: SignatureApplyPolicy<'a>,
    refused: Vec<(String, SqlValue)>,
}

impl ApplyPolicy for Recording<'_> {
    fn preflight(&mut self, changes: &RemoteChanges) -> Result<()> {
        self.inner.preflight(changes)
    }

    fn verdicts(&mut self, changes: &RemoteChanges) -> Result<Vec<Verdict>> {
        self.inner.verdicts(changes)
    }

    fn prepare_row(&mut self, tx: &Transaction<'_>, row: RowInput<'_>) -> Result<RowDecision> {
        self.inner.prepare_row(tx, row)
    }

    fn local_signer(&self, kind: LocalWriteKind) -> Option<&dyn SignatureProvider> {
        self.inner.local_signer(kind)
    }

    fn on_constraint(
        &mut self,
        _tx: &Transaction<'_>,
        attempted: RowWrite<'_>,
        _violation: ConstraintViolation,
        _error: &rusqlite::Error,
    ) -> Result<ConstraintDecision> {
        self.refused.extend(
            attempted
                .columns
                .iter()
                .map(|c| (c.change.column_name.clone(), c.value.clone())),
        );
        Ok(ConstraintDecision::SkipRow)
    }
}

#[test]
fn a_write_refused_after_a_unique_clear_reports_the_sent_values() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(
        &conn,
        "items",
        "kind TEXT, email TEXT UNIQUE CHECK (email IS NOT NULL OR kind IS NOT 'account')",
    );
    let older = hlc_ahead_of_now(&hlc, std::time::Duration::from_secs(60));
    let newer = hlc_ahead_of_now(&hlc, std::time::Duration::from_secs(120));
    let signer = TestSigner::new("local");
    let mut policy = Recording {
        inner: SignatureApplyPolicy::new(&signer),
        refused: Vec::new(),
    };
    apply_remote_changes(
        &mut conn,
        vec![change("items", "a", "email", &newer, json!("x"))],
        &hlc,
        &mut policy,
    )
    .unwrap();

    apply_remote_changes(
        &mut conn,
        vec![
            change("items", "b", "kind", &older, json!("account")),
            change("items", "b", "email", &older, json!("x")),
        ],
        &hlc,
        &mut policy,
    )
    .unwrap();

    let email = policy.refused.iter().find(|(c, _)| c == "email");
    assert_eq!(
        email,
        Some(&("email".to_string(), SqlValue::Text("x".into())))
    );
}
