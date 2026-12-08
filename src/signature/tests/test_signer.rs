//! `TestSigner`: the verdicts the crate's tests rely on.

use serde_json::{json, Value as JsonValue};

use crate::db::core::value::encode_hex;
use crate::signature::{SignatureProvider, TestSigner, Verdict};

fn sig(signer: &TestSigner, preimage: &[u8]) -> JsonValue {
    json!(encode_hex(&signer.sign_column(preimage).unwrap()))
}

#[test]
fn a_member_signature_is_valid_for_its_own_data_only() {
    let a = TestSigner::new("a");
    let signature = sig(&a, b"data");
    assert_eq!(a.verify_column(b"data", &signature), Verdict::Valid);
    assert_eq!(a.verify_column(b"other", &signature), Verdict::Invalid);
}

#[test]
fn a_signer_outside_the_registry_is_unknown_until_learned() {
    let a = TestSigner::new("a");
    let stranger = TestSigner::new("s");
    let signature = sig(&stranger, b"data");
    assert_eq!(a.verify_column(b"data", &signature), Verdict::UnknownSigner);
    a.learn("s");
    assert_eq!(a.verify_column(b"data", &signature), Verdict::Valid);
}

#[test]
fn a_revoked_signer_is_invalid() {
    let a = TestSigner::new("a");
    let b = a.member("b");
    let signature = sig(&b, b"data");
    assert_eq!(a.verify_column(b"data", &signature), Verdict::Valid);
    a.revoke("b");
    assert_eq!(a.verify_column(b"data", &signature), Verdict::Invalid);
}

#[test]
fn members_share_one_registry() {
    let a = TestSigner::new("a");
    let b = a.member("b");
    let signature = sig(&a, b"data");
    assert_eq!(b.verify_column(b"data", &signature), Verdict::Valid);
}

#[test]
fn malformed_signatures_are_invalid() {
    let a = TestSigner::new("a");
    for bad in [
        json!(null),
        json!(""),
        json!("zz"),
        json!({"sig": "00"}),
        json!("01"),
    ] {
        assert_eq!(a.verify_column(b"data", &bad), Verdict::Invalid, "{bad}");
    }
}
