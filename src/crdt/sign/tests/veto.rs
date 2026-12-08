//! The commit hook refuses a commit while a stamped column is unsigned, and
//! the transaction leaves nothing behind (spec 003, FR-001 safety net).

use rusqlite::Connection;

use crate::crdt::sign::pending::PendingColumn;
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

fn pending() -> PendingColumn {
    PendingColumn {
        table: "t".into(),
        row_key: r#"{"id":"a"}"#.into(),
        column: "id".into(),
    }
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
    ctx.record_pending(pending());

    let err = conn.execute_batch("COMMIT").unwrap_err();

    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation),
        "{err}"
    );
    assert!(conn.is_autocommit(), "the transaction is over");
    assert_eq!(rows(&conn), 0);
    assert!(!ctx.has_pending_signatures());
    assert!(!ctx.signing_deferred());
}

#[test]
fn a_commit_with_nothing_pending_goes_through() {
    let (conn, ctx) = connection();
    let _signing = ctx.defer_signing();
    conn.execute_batch("BEGIN; INSERT INTO t VALUES ('a');")
        .unwrap();
    ctx.record_pending(pending());
    assert_eq!(ctx.take_pending().len(), 1);

    conn.execute_batch("COMMIT").unwrap();

    assert_eq!(rows(&conn), 1);
}
