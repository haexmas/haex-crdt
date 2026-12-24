//! A merge write no rule covers, here two phones whose unique columns admit
//! no `NULL`, goes to the policy like any refused write: skipped, held or
//! aborting, and never leaving part of the merge behind.

use rusqlite::{Connection, Transaction};
use serde_json::json;

use super::{change, create_crdt_table, hlc_ahead_of_now, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, ApplyOutcome, ApplyPolicy, ConstraintDecision, ConstraintViolation,
    LocalWriteKind, RowDecision, RowInput, RowWrite, SignatureApplyPolicy,
};
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider, TestSigner, Verdict};

struct Deciding<'a> {
    inner: SignatureApplyPolicy<'a>,
    decision: fn() -> ConstraintDecision,
}

impl ApplyPolicy for Deciding<'_> {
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
        _attempted: RowWrite<'_>,
        _violation: ConstraintViolation,
        _error: &rusqlite::Error,
    ) -> Result<ConstraintDecision> {
        Ok((self.decision)())
    }
}

fn state(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT 'contact ' || id FROM contacts \
             UNION ALL SELECT 'phone ' || id || ' ' || contact_id FROM phones ORDER BY 1",
        )
        .unwrap();
    let rows = stmt.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// Applies a second contact for the address of `a`, whose phone would then
/// meet the one `a` has.
fn apply_duplicate(decision: fn() -> ConstraintDecision) -> (Result<ApplyOutcome>, Vec<String>) {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "contacts", "email TEXT");
    create_crdt_table(
        &conn,
        "phones",
        "contact_id TEXT NOT NULL REFERENCES contacts(id), number TEXT NOT NULL",
    );
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         CREATE UNIQUE INDEX contacts_email_merge ON contacts (email);
         CREATE UNIQUE INDEX phones_number ON phones (contact_id, number);
         INSERT INTO contacts (id, email) VALUES ('a', 'x');
         INSERT INTO phones (id, contact_id, number) VALUES ('pa', 'a', '1'), ('pb', 'b', '1');",
    )
    .unwrap();
    let at = hlc_ahead_of_now(&hlc, std::time::Duration::from_secs(60));
    let signer = TestSigner::new("local");
    let mut policy = Deciding {
        inner: SignatureApplyPolicy::new(&signer),
        decision,
    };

    let outcome = apply_remote_changes(
        &mut conn,
        vec![change("contacts", "b", "email", &at, json!("x"))],
        &hlc,
        &mut policy,
    );

    (outcome, state(&conn))
}

const UNTOUCHED: [&str; 3] = ["contact a", "phone pa a", "phone pb b"];

#[test]
fn a_skipped_merge_leaves_the_store_as_it_was() {
    let (outcome, state) = apply_duplicate(|| ConstraintDecision::SkipRow);

    let report = outcome.unwrap().report;
    assert_eq!((report.skipped_constraint, report.merged), (1, 0));
    assert_eq!(state, UNTOUCHED);
}

#[test]
fn a_held_merge_leaves_the_store_as_it_was() {
    let (outcome, state) = apply_duplicate(|| ConstraintDecision::Hold);

    assert_eq!(outcome.unwrap().report.held, 1);
    assert_eq!(state, UNTOUCHED);
}

#[test]
fn an_aborting_policy_gets_the_error() {
    let (outcome, state) = apply_duplicate(|| ConstraintDecision::Abort);

    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(state, UNTOUCHED);
}
