//! Opens a SQLCipher-encrypted database file and wires the CRDT UDFs plus the
//! per-transaction HLC hooks on the resulting connection.
//!
//! Four UDFs are registered on every connection this crate hands out:
//!
//! - `gen_uuid()` — fresh UUIDv4 per call (used by the delete-event trigger).
//! - `crdt_derived_id(namespace, value, …)` — the id derived from a natural
//!   key, see [`crate::derived_id`]. Registered before the migrations run.
//! - `current_hlc()` — the transaction-scoped HLC. Marked `INNOCUOUS` so it is
//!   legal from a trigger/view context under `trusted_schema=OFF`.
//! - `haex_sign_column(…)` — signs a column a trigger stamps, see
//!   [`crate::register_sign_column_udf`].
//!   Cross-statement stability inside a write transaction is provided by the
//!   [`crate::db::connection_context::ConnectionContext`] cache plus the
//!   commit/rollback/update hooks installed here.

use crate::crdt::columns::{HLC_FUNCTION_NAME, UUID_FUNCTION_NAME};
use crate::crdt::hlc::{HlcError, HlcService};
use crate::crdt::sign::udf::register_sign_column_udf;
use crate::db::connection_context::ConnectionContext;
use crate::db::error::DatabaseError;
use crate::derived_id::register_derived_id_udf;
use crate::signature::SignatureProvider;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags};
use std::sync::{Arc, Once};
use std::time::Duration;
use uuid::Uuid;

/// How many compiled statements a connection keeps.
const STATEMENT_CACHE_CAPACITY: usize = 64;

/// How often, a millisecond apart, the first open looks whether SQLCipher is
/// initialized.
const SQLCIPHER_ATTEMPTS: usize = 200;

/// Waits, once per process, until SQLCipher is initialized. SQLite reports
/// itself initialized before SQLCipher is, so an open that comes in between
/// cannot set its key. That initialization can also run in a thread that
/// opens a connection past this crate, so this looks until a key can be set. If
/// SQLCipher never gets ready, the open that follows reports it.
fn await_sqlcipher() {
    static READY: Once = Once::new();
    READY.call_once(|| {
        for _ in 0..SQLCIPHER_ATTEMPTS {
            let keyed = Connection::open_in_memory()
                .and_then(|conn| conn.pragma_update(None, "key", "probe"));
            if keyed.is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
}

/// Opens the file at `path` and gives the connection its key.
fn open_with_key(path: &str, key: &str, flags: OpenFlags) -> Result<Connection, DatabaseError> {
    await_sqlcipher();
    let conn = Connection::open_with_flags(path, flags).map_err(|source| {
        DatabaseError::ConnectionFailed {
            path: path.to_string(),
            source,
        }
    })?;

    // Database opens may legitimately race during first initialization. Let
    // SQLite wait for the other opener's short migration/config transaction
    // instead of surfacing a transient SQLITE_BUSY error to the caller.
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|source| DatabaseError::SqliteStep {
            step: "configure database busy timeout".to_string(),
            source,
        })?;

    conn.pragma_update(None, "key", key)
        .map_err(|source| DatabaseError::PragmaFailed {
            pragma: "key".to_string(),
            source,
        })?;
    Ok(conn)
}

/// Opens (or creates) the SQLCipher database at `path`, applies the encryption
/// key, enables foreign-key enforcement + WAL journaling, and installs the
/// CRDT UDFs and per-transaction hooks. The `HlcService`, the signature
/// provider and the `ConnectionContext` are captured by the `current_hlc()`
/// and `haex_sign_column()` UDFs, so callers must pass instances that
/// outlive the connection.
pub fn open_and_init_db(
    path: &str,
    key: &str,
    create: bool,
    hlc_service: HlcService,
    provider: Arc<dyn SignatureProvider>,
    context: ConnectionContext,
) -> Result<Connection, DatabaseError> {
    let flags = if create {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };

    let conn = open_with_key(path, key, flags)?;

    // A bulk write runs a handful of statements thousands of times; the
    // cache keeps them and the crate's own statements compiled (spec 009).
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);

    // Foreign-key enforcement (required for PRAGMA defer_foreign_keys to work).
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|source| DatabaseError::PragmaFailed {
            pragma: "foreign_keys".to_string(),
            source,
        })?;

    let fk_enabled: i32 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .map_err(|source| DatabaseError::PragmaFailed {
            pragma: "foreign_keys (verify)".to_string(),
            source,
        })?;
    if fk_enabled != 1 {
        return Err(DatabaseError::PragmaError {
            pragma: "foreign_keys".to_string(),
            reason: format!("PRAGMA foreign_keys returned {fk_enabled}, expected 1"),
        });
    }

    conn.create_scalar_function(
        UUID_FUNCTION_NAME,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        |_ctx| Ok(Uuid::new_v4().to_string()),
    )
    .map_err(|source| DatabaseError::SqliteStep {
        step: format!("register {UUID_FUNCTION_NAME} function"),
        source,
    })?;

    register_derived_id_udf(&conn)?;
    register_current_hlc_udf(&conn, hlc_service, context.clone())?;
    register_sign_column_udf(&conn, provider, context.clone())?;
    install_tx_hlc_hooks(&conn, context)?;

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode=WAL;", [], |row| row.get(0))
        .map_err(|source| DatabaseError::PragmaFailed {
            pragma: "journal_mode=WAL".to_string(),
            source,
        })?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(DatabaseError::PragmaError {
            pragma: "journal_mode=WAL".to_string(),
            reason: format!("expected WAL, got '{journal_mode}'"),
        });
    }

    Ok(conn)
}

/// Registers `current_hlc()` on the given connection. Exposed so tests that
/// build bare in-memory connections can wire the UDF with the same
/// `INNOCUOUS` flag set the crate uses in production.
pub fn register_current_hlc_udf(
    conn: &Connection,
    hlc_service: HlcService,
    context: ConnectionContext,
) -> Result<(), DatabaseError> {
    conn.create_scalar_function(
        HLC_FUNCTION_NAME,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        // Before the HLC is initialized (migrations and the bootstrap hook on
        // open) a delete trigger logs its entry with a NULL HLC, which the
        // open's stamp pass fills in, as it does for inserted rows.
        move |_ctx| match context.current_or_new_tx_hlc(&hlc_service) {
            Ok(ts) => Ok(Some(ts.to_string())),
            Err(HlcError::NotInitialized) => Ok(None),
            Err(e) => Err(rusqlite::Error::UserFunctionError(Box::new(e))),
        },
    )
    .map_err(|source| DatabaseError::SqliteStep {
        step: format!("register {HLC_FUNCTION_NAME} function"),
        source,
    })
}

/// Wires commit_hook, rollback_hook and preupdate_hook so the per-transaction
/// HLC slot behaves correctly:
///
/// - `commit_hook` / `rollback_hook` clear the slot at end-of-transaction.
/// - `preupdate_hook` flips the write-pending flag on the first row-level
///   INSERT/UPDATE/DELETE, so a stray read-only `SELECT current_hlc()`
///   cannot poison the HLC of a later write. It also records the table, which
///   `commit_hook` hands to the change observer and `rollback_hook` discards.
pub fn install_tx_hlc_hooks(
    conn: &Connection,
    context: ConnectionContext,
) -> Result<(), DatabaseError> {
    let ctx_commit = context.clone();
    conn.commit_hook(Some(move || {
        // A stamped column still unsigned: refuse the commit, which SQLite
        // turns into a rollback (spec 003, FR-001).
        if ctx_commit.has_pending_signatures() {
            ctx_commit.end_signing();
            ctx_commit.reset_tx_slot();
            ctx_commit.discard_changes();
            return true;
        }
        ctx_commit.end_signing();
        ctx_commit.reset_tx_slot();
        ctx_commit.publish_changes();
        false
    }))
    .map_err(|source| DatabaseError::SqliteStep {
        step: "install commit_hook".to_string(),
        source,
    })?;

    let ctx_rollback = context.clone();
    conn.rollback_hook(Some(move || {
        ctx_rollback.end_signing();
        ctx_rollback.reset_tx_slot();
        ctx_rollback.discard_changes();
    }))
    .map_err(|source| DatabaseError::SqliteStep {
        step: "install rollback_hook".to_string(),
        source,
    })?;

    let ctx_update = context;
    conn.preupdate_hook(Some(
        move |_action, _db: &str, table: &str, _case: &rusqlite::hooks::PreUpdateCase| {
            ctx_update.mark_write_pending();
            ctx_update.record_change(table);
        },
    ))
    .map_err(|source| DatabaseError::SqliteStep {
        step: "install preupdate_hook".to_string(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests;
