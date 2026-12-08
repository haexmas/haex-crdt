//! The commit hook refuses a commit while a stamped column is unsigned, and
//! the transaction leaves nothing behind (spec 003, FR-001 safety net).

use rusqlite::Connection;

use crate::db::connection_context::ConnectionContext;
use crate::db::core::install_tx_hlc_hooks;

fn connection() -> (Connection, ConnectionContext) {
    let conn = Connection::open_in_memory().unwrap();
    let ctx = ConnectionContext::new();
    install_tx_hlc_hooks(&conn, ctx.clone()).unwrap();
    conn.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY);")
        .unwrap();
    (conn, ctx)
}

/// Records row `a`'s `id` as a trigger would; whether the transaction
/// signs at commit.
fn stamp(ctx: &ConnectionContext) -> bool {
    let pk = [("id", rusqlite::types::ValueRef::Text(b"a"))];
    ctx.record_stamp_if_deferred("t", "id", Some("1/x"), &pk)
        .unwrap()
}

fn rows(conn: &Connection) -> i64 {
    conn.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_commit_with_an_unsigned_column_is_refused_and_rolled_back() {
    let (conn, ctx) = connection();
    let _signing = ctx.defer_signing();
    conn.execute_batch("BEGIN; INSERT INTO t VALUES ('a');")
        .unwrap();
    assert!(stamp(&ctx));

    let err = conn.execute_batch("COMMIT").unwrap_err();

    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation),
        "{err}"
    );
    assert!(conn.is_autocommit(), "the transaction is over");
    assert_eq!(rows(&conn), 0);
    assert!(!ctx.has_pending_signatures());
    assert!(!stamp(&ctx), "signing is immediate again");
}

#[test]
fn a_commit_with_nothing_pending_goes_through() {
    let (conn, ctx) = connection();
    let _signing = ctx.defer_signing();
    conn.execute_batch("BEGIN; INSERT INTO t VALUES ('a');")
        .unwrap();
    assert!(stamp(&ctx));
    assert_eq!(ctx.take_pending().len(), 1);

    conn.execute_batch("COMMIT").unwrap();

    assert_eq!(rows(&conn), 1);
}
