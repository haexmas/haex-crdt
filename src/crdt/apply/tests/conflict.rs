use serde_json::json;

use super::super::conflict::{displaced_digest, parse_displaced};

#[test]
fn displaced_signatures_preserve_json_and_ignore_null() {
    let parsed = parse_displaced(
        r#"{"array":{"value":1,"hlc":"1/0","sig":["provider",7]},"missing":{"value":2,"hlc":"2/0"},"null":{"value":3,"hlc":"3/0","sig":null},"object":{"value":4,"hlc":"4/0","sig":{"provider":"opaque"}}}"#,
    )
    .unwrap();
    let signatures: Vec<_> = parsed
        .into_iter()
        .map(|value| (value.column, value.signature))
        .collect();
    assert_eq!(
        signatures,
        vec![
            ("array".into(), Some(json!(["provider", 7]))),
            ("missing".into(), None),
            ("null".into(), None),
            ("object".into(), Some(json!({"provider": "opaque"}))),
        ]
    );
}

#[test]
fn different_displaced_snapshots_with_one_claim_hlc_get_distinct_digests() {
    let first = r#"{"locale":{"value":"en","hlc":"1/0"},"slug":{"value":"same","hlc":"2/0"}}"#;
    let second = r#"{"locale":{"value":"fr","hlc":"1/0"},"slug":{"value":"same","hlc":"2/0"}}"#;

    assert_ne!(displaced_digest(first), displaced_digest(second));
    assert_eq!(displaced_digest(first), displaced_digest(first));
}
