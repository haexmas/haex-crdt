//! The canonical row key (`row_key_json`).

use serde_json::json;

use crate::crdt::scanner::row_key::row_key_json;

fn key(pairs: &[(&str, serde_json::Value)]) -> String {
    row_key_json(pairs.iter().map(|(c, v)| (*c, v))).unwrap()
}

#[test]
fn keys_of_every_type_are_compact_json() {
    assert_eq!(key(&[("id", json!("a"))]), r#"{"id":"a"}"#);
    assert_eq!(key(&[("id", json!(7))]), r#"{"id":7}"#);
    assert_eq!(key(&[("id", json!(1.5))]), r#"{"id":1.5}"#);
    assert_eq!(
        key(&[("id", json!({"$blob_hex": "abab"}))]),
        r#"{"id":{"$blob_hex":"abab"}}"#
    );
}

#[test]
fn a_composite_key_keeps_declaration_order() {
    assert_eq!(
        key(&[("z", json!("1")), ("a", json!("2"))]),
        r#"{"z":"1","a":"2"}"#
    );
}

#[test]
fn names_and_text_are_escaped() {
    assert_eq!(key(&[("i\"d", json!("a\"b"))]), r#"{"i\"d":"a\"b"}"#);
}
