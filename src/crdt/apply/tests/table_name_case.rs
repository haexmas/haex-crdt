//! A table is named by its exact stored name: a change spelling it in other
//! letter case must not write it past what is recorded under that name.

use serde_json::json;

use super::{change, create_crdt_table, make_fixture};
use crate::crdt::apply::{apply_remote_changes, SignatureApplyPolicy};
use crate::signature::TestSigner;

const OLDER: &str = "0000000000000001/abcdef0000000000000000000000";

#[test]
fn another_spelling_of_the_table_name_does_not_revive_a_deleted_row() {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT");
    let tx = conn.unchecked_transaction().unwrap();
    crate::crdt::trigger::setup_triggers_for_table(&tx, "items", false).unwrap();
    tx.commit().unwrap();
    conn.execute_batch("INSERT INTO items (id, body) VALUES ('r1', 'mine')")
        .unwrap();
    conn.execute_batch("DELETE FROM items WHERE id = 'r1'")
        .unwrap();

    let signer = TestSigner::new("local");
    let result = apply_remote_changes(
        &mut conn,
        vec![change("ITEMS", "r1", "body", OLDER, json!("stale"))],
        &hlc,
        &mut SignatureApplyPolicy::new(&signer),
    );

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0, "the deleted row must stay deleted: {result:?}");
}
