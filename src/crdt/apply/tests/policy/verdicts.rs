//! `ApplyPolicy::verdicts`: the default refuses, the signature adapter asks
//! its provider and refuses a change without a signature.

use rusqlite::Transaction;
use serde_json::json;

use crate::crdt::apply::{ApplyPolicy, RowDecision, RowInput, SignatureApplyPolicy};
use crate::crdt::scanner::ColumnChange;
use crate::db::core::value::encode_hex;
use crate::error::Result;
use crate::signature::{RemoteChanges, SignatureProvider, TestSigner, Verdict};

fn change(column: &str, sig: Option<serde_json::Value>) -> ColumnChange {
    ColumnChange {
        table_name: "items".into(),
        row_pks: r#"{"id":"a"}"#.into(),
        column_name: column.into(),
        hlc_timestamp: "7570750766596325376/0f2c8a8e1b2f4c3d9e8f7a6b5c4d3e2f".into(),
        value: json!("v"),
        device_id: "d".into(),
        sig,
        delivered_at: None,
    }
}

fn signed(signer: &TestSigner, column: &str) -> ColumnChange {
    let mut c = change(column, None);
    let preimage = crate::crdt::apply::column_sig_preimage(&c);
    c.sig = Some(json!(encode_hex(&signer.sign_column(&preimage).unwrap())));
    c
}

struct Silent;

impl ApplyPolicy for Silent {
    fn preflight(&mut self, _changes: &RemoteChanges) -> Result<()> {
        Ok(())
    }
    fn prepare_row(&mut self, _tx: &Transaction<'_>, _row: RowInput<'_>) -> Result<RowDecision> {
        Ok(RowDecision::Skip)
    }
}

#[test]
fn a_policy_that_does_not_verify_refuses_every_change() {
    let signer = TestSigner::new("a");
    let batch = vec![signed(&signer, "title"), change("body", None)];
    assert_eq!(
        Silent.verdicts(&batch).unwrap(),
        vec![Verdict::Invalid, Verdict::Invalid]
    );
}

#[test]
fn the_signature_adapter_asks_its_provider() {
    let signer = TestSigner::new("a");
    let stranger = TestSigner::new("s");
    let mut altered = signed(&signer, "note");
    altered.value = json!("changed");
    let batch = vec![
        signed(&signer, "title"),
        change("body", None),
        signed(&stranger, "tag"),
        altered,
    ];
    let verdicts = SignatureApplyPolicy::new(&signer).verdicts(&batch).unwrap();
    assert_eq!(
        verdicts,
        vec![
            Verdict::Valid,
            Verdict::Invalid,
            Verdict::UnknownSigner,
            Verdict::Invalid
        ]
    );
}
