//! `Database::resign_rejected_once` signs again the values the provider's check answers `Invalid`,
//! keeps their HLC, queues them for resend and runs once per key (spec 010).

use rusqlite::Connection;
use serde_json::Value as JsonValue;

use super::super::sign_upgrade::{FAIL_BEFORE_BATCH, TEST_BATCH_ROWS};
use super::super::*;
use super::sign_upgrade::{queued, raw, ITEMS};
use super::{source, Fixture};
use crate::signature::{AuthorId, SignatureProvider, Verdict};
use crate::table_names::TABLE_CRDT_CONFIGS;

const GOOD: &str = "676f6f64";
const BAD: &str = "626164";
const UNKNOWN: &str = "756e6b";

/// Signs `good`; answers `Invalid` for a stored `bad`, `UnknownSigner` for `unk`, `Valid` for the rest.
struct Picky;

impl SignatureProvider for Picky {
    fn sign_column(&self, _preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(b"good".to_vec())
    }

    fn verify_column(&self, _preimage: &[u8], sig: &JsonValue) -> Verdict {
        match sig.as_str() {
            Some(UNKNOWN) => Verdict::UnknownSigner,
            Some(BAD) => Verdict::Invalid,
            _ => Verdict::Valid,
        }
    }

    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

fn fixture() -> Fixture {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    fx.config.signature_provider = std::sync::Arc::new(Picky);
    fx
}

/// A store with the rows `a`, `b` and `c` (title and body each), closed. The stored signatures are
/// those of `sigs`: `(id, title, body)`.
fn store_with(fx: &Fixture, sigs: &[(&str, &str, &str)]) {
    let db = Database::open(fx.config.clone()).unwrap();
    for (id, _, _) in sigs {
        db.write(|tx| {
            tx.execute(
                &format!("INSERT INTO items (id, title, body) VALUES ('{id}', 't', 'b')"),
                &[],
            )
        })
        .unwrap();
    }
    drop(db);
    set_signatures(&raw(fx), sigs);
    // What the writes queued is not what the test looks at.
    raw(fx)
        .execute(
            &format!("DELETE FROM {}", crate::table_names::TABLE_RESEND),
            [],
        )
        .unwrap();
}

fn set_signatures(conn: &Connection, sigs: &[(&str, &str, &str)]) {
    for (id, title, body) in sigs {
        conn.execute(
            "UPDATE items SET haex_column_sigs_no_sync = ?1 WHERE id = ?2",
            [&format!(r#"{{"title":"{title}","body":"{body}"}}"#), *id],
        )
        .unwrap();
    }
}

fn stored(conn: &Connection, id: &str) -> (String, String) {
    conn.query_row(
        "SELECT haex_column_sigs_no_sync, haex_column_hlcs_no_sync FROM items WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn sig_of(sigs: &str, column: &str) -> String {
    let map: JsonValue = serde_json::from_str(sigs).unwrap();
    map[column].as_str().unwrap().to_string()
}

fn recorded(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        &format!("SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
        [key],
        |r| r.get(0),
    )
    .ok()
}

#[test]
fn a_rejected_value_is_signed_again_under_its_hlc_and_queued() {
    let fx = fixture();
    store_with(
        &fx,
        &[("a", BAD, GOOD), ("b", UNKNOWN, GOOD), ("c", GOOD, GOOD)],
    );
    let before: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|id| stored(&raw(&fx), id))
        .collect();

    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(db.resign_rejected_once("attest-1").unwrap(), 1);
    drop(db);

    let conn = raw(&fx);
    let after: Vec<_> = ["a", "b", "c"].iter().map(|id| stored(&conn, id)).collect();
    assert_eq!(
        sig_of(&after[0].0, "title"),
        GOOD,
        "the rejected value is signed again"
    );
    assert_eq!(sig_of(&after[0].0, "body"), GOOD);
    assert_eq!(after[0].1, before[0].1, "its HLC is the one it had");
    assert_eq!(after[1], before[1], "an unknown signer is left alone");
    assert_eq!(after[2], before[2], "a verified value is left alone");

    let entries = queued(&conn);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(
        (
            entries[0].0.as_str(),
            entries[0].1.as_str(),
            entries[0].2.as_str()
        ),
        ("items", r#"{"id":"a"}"#, "title")
    );
    assert_eq!(
        recorded(&conn, "signatures_resigned:attest-1").as_deref(),
        Some("complete")
    );
}

#[test]
fn a_rejected_column_does_not_stamp_an_unselected_column() {
    let fx = fixture();
    store_with(&fx, &[("a", BAD, GOOD)]);
    let conn = raw(&fx);
    let (_, hlcs) = stored(&conn, "a");
    let mut hlcs: JsonValue = serde_json::from_str(&hlcs).unwrap();
    hlcs.as_object_mut().unwrap().remove("body");
    conn.execute(
        "UPDATE items SET haex_column_hlcs_no_sync = ?1 WHERE id = 'a'",
        [hlcs.to_string()],
    )
    .unwrap();
    drop(conn);

    let before = stored(&raw(&fx), "a").1;
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(db.resign_rejected_once("attest-1").unwrap(), 1);
    drop(db);

    let after = stored(&raw(&fx), "a").1;
    let before: JsonValue = serde_json::from_str(&before).unwrap();
    let after: JsonValue = serde_json::from_str(&after).unwrap();
    assert_eq!(
        after, before,
        "body was not selected and must remain unstamped"
    );
}

#[test]
fn completing_a_key_does_not_delete_a_longer_keys_cursor() {
    let fx = fixture();
    store_with(&fx, &[("a", GOOD, GOOD)]);
    let conn = raw(&fx);
    conn.execute(
        &format!("INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) VALUES (?1, 'system', ?2)"),
        ["signatures_resigned_table:repair:next:items", "[\"a\"]"],
    )
    .unwrap();
    drop(conn);

    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(db.resign_rejected_once("repair").unwrap(), 0);
    drop(db);

    assert_eq!(
        recorded(&raw(&fx), "signatures_resigned_table:repair:next:items").as_deref(),
        Some("[\"a\"]"),
        "the other pass keeps its committed cursor"
    );
}

#[test]
fn a_second_call_with_the_key_does_nothing_and_another_key_runs_again() {
    let fx = fixture();
    store_with(&fx, &[("a", BAD, GOOD)]);
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(db.resign_rejected_once("attest-1").unwrap(), 1);
    drop(db);

    set_signatures(&raw(&fx), &[("a", BAD, GOOD)]);
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(
        db.resign_rejected_once("attest-1").unwrap(),
        0,
        "the key was used"
    );
    assert_eq!(
        db.resign_rejected_once("attest-2").unwrap(),
        1,
        "another key runs again"
    );
}

#[test]
fn a_store_with_nothing_rejected_records_the_key() {
    let fx = fixture();
    store_with(&fx, &[("a", GOOD, GOOD)]);
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(db.resign_rejected_once("attest-1").unwrap(), 0);
    drop(db);
    let conn = raw(&fx);
    assert_eq!(
        recorded(&conn, "signatures_resigned:attest-1").as_deref(),
        Some("complete")
    );
    assert!(queued(&conn).is_empty());
}

#[test]
fn an_interrupted_pass_resumes_after_the_last_committed_batch() {
    let fx = fixture();
    store_with(
        &fx,
        &[("a", BAD, GOOD), ("b", GOOD, GOOD), ("c", GOOD, BAD)],
    );
    let db = Database::open(fx.config.clone()).unwrap();

    // One row per batch. The conflict table, the delete log and the merge records come first and
    // are batches 0, 1 and 2, then the rows `a`, `b`, `c` of `items` are batches 3, 4, 5:
    // stopping before batch 4 leaves `a` signed and `c` for later.
    TEST_BATCH_ROWS.with(|n| n.set(Some(1)));
    FAIL_BEFORE_BATCH.with(|n| n.set(Some(4)));
    let stopped = db.resign_rejected_once("attest-1");
    FAIL_BEFORE_BATCH.with(|n| n.set(None));
    assert!(stopped.is_err(), "the pass stops before its third batch");
    let midway = raw(&fx);
    assert_eq!(
        sig_of(&stored(&midway, "a").0, "title"),
        GOOD,
        "a batch committed"
    );
    assert_eq!(
        sig_of(&stored(&midway, "c").0, "body"),
        BAD,
        "the rest waits"
    );
    drop(midway);
    assert_eq!(
        recorded(&raw(&fx), "signatures_resigned:attest-1"),
        None,
        "an unfinished pass is not recorded"
    );

    let rest = db.resign_rejected_once("attest-1").unwrap();
    TEST_BATCH_ROWS.with(|n| n.set(None));
    assert_eq!(rest, 1, "only what the first batch left");
    drop(db);

    let conn = raw(&fx);
    for id in ["a", "b", "c"] {
        let sigs = stored(&conn, id).0;
        assert_eq!(sig_of(&sigs, "title"), GOOD, "{id}");
        assert_eq!(sig_of(&sigs, "body"), GOOD, "{id}");
    }
    let signed: Vec<_> = queued(&conn).into_iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(
        signed,
        vec![
            (r#"{"id":"a"}"#.to_string(), "title".to_string()),
            (r#"{"id":"c"}"#.to_string(), "body".to_string())
        ]
    );
    assert!(recorded(&conn, "signatures_resigned_table:attest-1:items").is_none());
}

#[test]
fn a_key_that_is_empty_too_long_or_not_printable_fails_before_it_writes() {
    let fx = fixture();
    store_with(&fx, &[("a", BAD, GOOD)]);
    let db = Database::open(fx.config.clone()).unwrap();
    for key in ["", "a b", "caf\u{e9}", &"k".repeat(65)] {
        assert!(db.resign_rejected_once(key).is_err(), "{key:?}");
    }
    drop(db);
    let conn = raw(&fx);
    assert_eq!(sig_of(&stored(&conn, "a").0, "title"), BAD);
    assert!(queued(&conn).is_empty());
}
