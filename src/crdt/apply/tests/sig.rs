//! Signature preflight tests: the trust contract from plan §4.2.
//!
//! The engine calls `on_before_apply` first, whose refusal aborts the whole
//! batch before any write, then asks for a verdict per change. A change
//! without a valid signature refuses only its own transaction group
//! (spec 003).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value as JsonValue};

use super::{change, create_crdt_table, make_fixture};
use crate::crdt::apply::{
    apply_remote_changes, column_sig_preimage, column_sig_preimage_from_parts, SignatureApplyPolicy,
};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hold::RefusalReason;
use crate::crdt::scanner::ColumnChange;
use crate::error::{Error, Result};
use crate::signature::{
    AuthorId, NoopSignatureProvider, RemoteChanges, SignatureProvider, Verdict,
};

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";

fn signed(change: ColumnChange, sig: JsonValue) -> ColumnChange {
    ColumnChange {
        sig: Some(sig),
        ..change
    }
}

// ---------- rejecting-at-N provider ----------------------------------------

struct RejectAt {
    fail_at: usize,
    calls: Arc<AtomicUsize>,
}
impl SignatureProvider for RejectAt {
    fn sign_column(&self, _p: &[u8]) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
    fn verify_column(&self, _p: &[u8], sig: &JsonValue) -> Verdict {
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        let target = sig
            .as_object()
            .and_then(|m| m.get("idx"))
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        if target == Some(self.fail_at) || n == self.fail_at {
            Verdict::Invalid
        } else {
            Verdict::Valid
        }
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

// ---------- on_before_apply-hook provider ---------------------------------

struct HookProvider {
    hook_fired: Arc<AtomicBool>,
    reject: bool,
}
impl SignatureProvider for HookProvider {
    fn sign_column(&self, _p: &[u8]) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
    fn verify_column(&self, _p: &[u8], _sig: &JsonValue) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
    fn on_before_apply(&self, _changes: &RemoteChanges) -> Result<()> {
        self.hook_fired.store(true, Ordering::Relaxed);
        if self.reject {
            Err(Error::Hlc("vetoed by the hook".into()))
        } else {
            Ok(())
        }
    }
}

// --- tests ----------------------------------------------------------------

#[test]
fn on_before_apply_rejection_aborts_the_batch_before_any_write() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");

    let fired = Arc::new(AtomicBool::new(false));
    let provider = HookProvider {
        hook_fired: fired.clone(),
        reject: true,
    };
    let err = apply_remote_changes(
        &mut conn,
        vec![change("items", "r1", "body", HLC1, json!("v"))],
        &hlc,
        &mut SignatureApplyPolicy::new(&provider),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Hlc(ref reason) if reason == "vetoed by the hook"));
    assert!(fired.load(Ordering::Relaxed), "hook must have fired");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0, "no write may have landed");
}

#[test]
fn an_invalid_signature_refuses_only_its_group() {
    // First group verifies, the second does not: the first applies, the
    // second is refused and named by its change's batch index.
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");

    let calls = Arc::new(AtomicUsize::new(0));
    let provider = RejectAt {
        fail_at: 1,
        calls: calls.clone(),
    };
    let batch = vec![
        signed(
            change("items", "r1", "body", HLC1, json!("a")),
            json!({"idx": 0}),
        ),
        signed(
            change("items", "r2", "body", HLC2, json!("b")),
            json!({"idx": 1}),
        ),
    ];
    let outcome = apply_remote_changes(
        &mut conn,
        batch,
        &hlc,
        &mut SignatureApplyPolicy::new(&provider),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 1);
    assert_eq!(outcome.report.refused_signature, 1);
    assert_eq!(outcome.groups.refused.len(), 1);
    assert_eq!(outcome.groups.refused[0].hlc, HLC2);
    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { change: Some(1) }
    );
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM items")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(ids, vec!["r1".to_string()]);
}

#[test]
fn a_change_without_a_signature_refuses_its_group() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");

    let outcome = apply_remote_changes(
        &mut conn,
        vec![ColumnChange {
            sig: None,
            ..change("items", "r1", "body", HLC1, json!("v"))
        }],
        &hlc,
        &mut SignatureApplyPolicy::new(&NoopSignatureProvider),
    )
    .unwrap();

    assert_eq!(outcome.report.applied, 0);
    assert_eq!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { change: Some(0) }
    );
}

#[test]
fn accepted_sig_lands_in_column_sigs_json_map() {
    // A verified sig must persist in the column-sigs map so a downstream
    // peer can relay the change without re-signing.
    struct AcceptAll;
    impl SignatureProvider for AcceptAll {
        fn sign_column(&self, _p: &[u8]) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn verify_column(&self, _p: &[u8], _sig: &JsonValue) -> Verdict {
            Verdict::Valid
        }
        fn author_id(&self) -> AuthorId {
            AuthorId::anonymous()
        }
    }

    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");

    let sig = json!({"authorDid": "did:key:zAlice", "sig": "base64bytes"});
    let batch = vec![signed(
        change("items", "r1", "body", HLC1, json!("v")),
        sig.clone(),
    )];
    apply_remote_changes(
        &mut conn,
        batch,
        &hlc,
        &mut SignatureApplyPolicy::new(&AcceptAll),
    )
    .unwrap();

    let sigs_json: String = conn
        .query_row(
            &format!("SELECT {COLUMN_SIGS_COLUMN} FROM items WHERE id = 'r1'"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sigs: serde_json::Map<String, JsonValue> = serde_json::from_str(&sigs_json).unwrap();
    assert_eq!(sigs.get("body"), Some(&sig));

    // A newer value replaces the old value's signature with its own.
    let newer = change("items", "r1", "body", HLC2, json!("new-value"));
    let newer_sig = newer.sig.clone().unwrap();
    apply_remote_changes(
        &mut conn,
        vec![newer],
        &hlc,
        &mut SignatureApplyPolicy::new(&crate::TestSigner::new("local")),
    )
    .unwrap();
    let sigs_json: String = conn
        .query_row(
            &format!("SELECT {COLUMN_SIGS_COLUMN} FROM items WHERE id = 'r1'"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sigs: serde_json::Map<String, JsonValue> = serde_json::from_str(&sigs_json).unwrap();
    assert_eq!(sigs.get("body"), Some(&newer_sig));
}

#[test]
fn preimage_is_deterministic_and_field_sensitive() {
    // Sanity: identical fields → identical preimage; a swapped field breaks
    // it. The apply engine's verifier relies on the sender using the same
    // preimage, so a stable byte layout is load-bearing.
    let c1 = change("items", "r1", "body", HLC1, json!("v"));
    let c2 = change("items", "r1", "body", HLC1, json!("v"));
    assert_eq!(column_sig_preimage(&c1), column_sig_preimage(&c2));

    let c3 = change("items", "r1", "title", HLC1, json!("v"));
    assert_ne!(column_sig_preimage(&c1), column_sig_preimage(&c3));
}

struct LegacyBlobSignatureProvider {
    legacy_preimage: Vec<u8>,
}

impl SignatureProvider for LegacyBlobSignatureProvider {
    fn sign_column(&self, _preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }

    fn verify_column(&self, preimage: &[u8], _sig: &JsonValue) -> Verdict {
        if preimage == self.legacy_preimage {
            Verdict::Valid
        } else {
            Verdict::Invalid
        }
    }

    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

#[test]
fn legacy_blob_value_signature_is_accepted_after_encoding_migration() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body BLOB");
    let value = json!({"$blob_hex": "deadbeef"});
    let legacy_preimage =
        column_sig_preimage_from_parts("items", r#"{"id":"r1"}"#, "body", HLC1, &json!("3q2+7w=="));
    let provider = LegacyBlobSignatureProvider { legacy_preimage };

    apply_remote_changes(
        &mut conn,
        vec![signed(
            change("items", "r1", "body", HLC1, value),
            json!("legacy"),
        )],
        &hlc,
        &mut SignatureApplyPolicy::new(&provider),
    )
    .expect("legacy BLOB value signature must remain valid");

    let stored: Vec<u8> = conn
        .query_row("SELECT body FROM items WHERE id = 'r1'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, b"\xde\xad\xbe\xef");
}

#[test]
fn legacy_blob_primary_key_signature_is_accepted_after_encoding_migration() {
    let (mut conn, hlc, _dev) = make_fixture();
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id BLOB PRIMARY KEY NOT NULL,
             body TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .unwrap();
    let row_pks = r#"{"id":{"$blob_hex":"deadbeef"}}"#;
    let legacy_preimage = column_sig_preimage_from_parts(
        "items",
        r#"{"id":"3q2+7w=="}"#,
        "body",
        HLC1,
        &json!("value"),
    );
    let provider = LegacyBlobSignatureProvider { legacy_preimage };

    apply_remote_changes(
        &mut conn,
        vec![signed(
            ColumnChange {
                table_name: "items".to_string(),
                row_pks: row_pks.to_string(),
                column_name: "body".to_string(),
                hlc_timestamp: HLC1.to_string(),
                value: json!("value"),
                device_id: String::new(),
                sig: None,
                delivered_at: None,
            },
            json!("legacy"),
        )],
        &hlc,
        &mut SignatureApplyPolicy::new(&provider),
    )
    .expect("legacy BLOB primary-key signature must remain valid");

    let stored: Vec<u8> = conn
        .query_row("SELECT id FROM items", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, b"\xde\xad\xbe\xef");
}
