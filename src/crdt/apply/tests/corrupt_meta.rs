//! A corrupt per-column HLC or signature map on an existing row fails the
//! apply instead of reading as empty, which would let every remote column
//! win LWW and drop the other columns' HLCs or signatures on write.

use serde_json::json;

use super::{change, create_crdt_table, make_fixture};
use crate::crdt::apply::{apply_remote_changes, SignatureApplyPolicy};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN};
use crate::db::error::DatabaseError;
use crate::error::Error;
use crate::signature::NoopSignatureProvider;

const HLC1: &str = "0000000000000001/abcdef0000000000000000000000";
const HLC2: &str = "0000000000000002/abcdef0000000000000000000000";

fn apply_over_corrupt(column: &str) -> Error {
    let (mut conn, hlc, _dev) = make_fixture();
    create_crdt_table(&conn, "items", "body TEXT, note TEXT");
    apply_remote_changes(
        &mut conn,
        vec![
            change("items", "r1", "body", HLC1, json!("v1")),
            change("items", "r1", "note", HLC1, json!("n1")),
        ],
        &hlc,
        &mut SignatureApplyPolicy::new(&NoopSignatureProvider),
    )
    .unwrap();
    conn.execute(
        &format!("UPDATE items SET {column} = 'not json' WHERE id = 'r1'"),
        [],
    )
    .unwrap();
    apply_remote_changes(
        &mut conn,
        vec![change("items", "r1", "body", HLC2, json!("v2"))],
        &hlc,
        &mut SignatureApplyPolicy::new(&NoopSignatureProvider),
    )
    .unwrap_err()
}

#[test]
fn a_corrupt_column_hlc_map_fails_the_apply() {
    let err = apply_over_corrupt(COLUMN_HLCS_COLUMN);
    assert!(
        matches!(
            err,
            Error::Database(DatabaseError::SerializationError { .. })
        ),
        "got {err:?}"
    );
}

#[test]
fn a_corrupt_column_sig_map_fails_the_apply() {
    let err = apply_over_corrupt(COLUMN_SIGS_COLUMN);
    assert!(
        matches!(
            err,
            Error::Database(DatabaseError::SerializationError { .. })
        ),
        "got {err:?}"
    );
}
