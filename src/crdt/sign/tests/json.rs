//! `sign_columns_json`.

use serde_json::{json, Value as JsonValue};

use crate::crdt::apply::column_sig_preimage_from_parts;
use crate::crdt::sign::json::{sign_columns_json, ColumnToSign};
use crate::error::Result;
use crate::signature::{AuthorId, SignatureProvider, Verdict};

struct Echo {
    count_delta: isize,
}

impl SignatureProvider for Echo {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(preimage.to_vec())
    }
    fn sign_columns(&self, preimages: &[Vec<u8>]) -> Result<Vec<Vec<u8>>> {
        let mut out: Vec<Vec<u8>> = preimages.to_vec();
        if self.count_delta < 0 {
            out.pop();
        }
        Ok(out)
    }
    fn verify_column(&self, _preimage: &[u8], _sig: &JsonValue) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn each_column_is_signed_over_its_own_signed_data() {
    let (title, body) = (json!("t"), json!(null));
    let columns = [
        ColumnToSign {
            column: "title",
            hlc: "h1",
            value: &title,
        },
        ColumnToSign {
            column: "body",
            hlc: "h2",
            value: &body,
        },
    ];
    let map =
        sign_columns_json(&Echo { count_delta: 0 }, "items", r#"{"id":"a"}"#, &columns).unwrap();

    let expected = column_sig_preimage_from_parts("items", r#"{"id":"a"}"#, "title", "h1", &title);
    assert_eq!(map["title"], json!(hex(&expected)));
    let expected = column_sig_preimage_from_parts("items", r#"{"id":"a"}"#, "body", "h2", &body);
    assert_eq!(map["body"], json!(hex(&expected)));
}

#[test]
fn a_provider_returning_too_few_signatures_is_an_error() {
    let value = json!(1);
    let columns = [ColumnToSign {
        column: "n",
        hlc: "h",
        value: &value,
    }];
    assert!(sign_columns_json(&Echo { count_delta: -1 }, "t", "{}", &columns).is_err());
}

#[test]
fn no_columns_ask_the_provider_nothing() {
    let map = sign_columns_json(&Echo { count_delta: -1 }, "t", "{}", &[]).unwrap();
    assert!(map.is_empty());
}

#[test]
fn an_empty_signature_is_an_error() {
    let value = json!(1);
    let columns = [ColumnToSign {
        column: "n",
        hlc: "h",
        value: &value,
    }];
    let error = sign_columns_json(&crate::NoopSignatureProvider, "t", "{}", &columns)
        .expect_err("an empty signature signs nothing");
    assert!(error.to_string().contains("empty signature"), "{error}");
}
