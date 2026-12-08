//! A custom `ApplyPolicy` that does not implement `verdicts` refuses every
//! group of a signed batch: forgetting to verify fails loudly instead of
//! accepting everything (spec 003, R4).

use rusqlite::Transaction;
use serde_json::json;

use super::super::{change, create_crdt_table, make_fixture};
use super::{accept_all, HLC1, HLC2};
use crate::crdt::apply::{apply_remote_changes, ApplyPolicy, RowDecision, RowInput};
use crate::crdt::hold::RefusalReason;
use crate::error::Result;
use crate::signature::RemoteChanges;

struct Unverifying;

impl ApplyPolicy for Unverifying {
    fn preflight(&mut self, _changes: &RemoteChanges) -> Result<()> {
        Ok(())
    }
    fn prepare_row(&mut self, _tx: &Transaction<'_>, row: RowInput<'_>) -> Result<RowDecision> {
        accept_all(&row)
    }
}

#[test]
fn a_policy_without_verdicts_refuses_every_group() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let batch = vec![
        change("items", "r1", "body", HLC1, json!("a")),
        change("items", "r2", "body", HLC2, json!("b")),
    ];

    let outcome = apply_remote_changes(&mut conn, batch, &hlc, &mut Unverifying).unwrap();

    assert_eq!(outcome.report.applied, 0);
    assert_eq!(outcome.report.refused_signature, 2);
    let reasons: Vec<RefusalReason> = outcome.groups.refused.iter().map(|r| r.reason).collect();
    assert_eq!(
        reasons,
        vec![
            RefusalReason::Signature { change: Some(0) },
            RefusalReason::Signature { change: Some(1) }
        ]
    );
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}
