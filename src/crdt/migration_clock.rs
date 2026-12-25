//! The clock of a value a consumer migration changes (spec 014).
//!
//! A migration runs on every device at its own time, on whatever value that
//! device holds. Its result replaces the value it was computed from and must
//! lose to every later edit, so it gets that value's clock with the time
//! raised by one. The clock service leaves that time free after each write of
//! the node. The node stays: devices that migrate the same value then
//! hold the same clock and have nothing to exchange, and the clock exists
//! while a store opens, before its device id is known.
//!
//! While a migration writes, the synced tables carry update triggers that
//! stamp this way. A row in the crate's configuration tells triggers created
//! meanwhile to do the same. Both end in the migration's transaction, so they
//! are never committed, and an ordinary write pays nothing for them.

use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, Transaction};
use serde_json::{Map, Value as JsonValue};

use crate::crdt::hlc::hlc_max;
use crate::crdt::hlc_order::just_above;
use crate::crdt::trigger::renew_update_triggers;
use crate::db::error::DatabaseError;
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Configuration key present while a consumer migration writes.
const MIGRATION_KEY: &str = "consumer_migration";
/// SQL function: the clock of a migrated value, from its previous clock.
pub(crate) const MIGRATED_HLC_FUNCTION: &str = "haex_migrated_hlc";
/// SQL function: the newest clock among a row's column clocks and its own.
pub(crate) const NEWEST_HLC_FUNCTION: &str = "haex_newest_hlc";

/// HLC of a column added to rows that already exist. It is older than any
/// real write, so a value another device wrote to the column wins over the
/// default every existing row received, while the default still ships and
/// fills the column on a device that never wrote it.
pub(crate) const BASELINE_HLC: &str = "0/1";

/// Whether a consumer migration that writes runs.
pub(crate) fn is_marked(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached(&format!(
        "SELECT 1 FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"
    ))?
    .exists([MIGRATION_KEY])
}

/// Prepares `tx` for a consumer migration's first write. Asked before each
/// one: a `ROLLBACK TO` a savepoint undoes it.
pub(crate) fn begin(tx: &Transaction<'_>) -> Result<(), DatabaseError> {
    if is_marked(tx)? {
        return Ok(());
    }
    tx.execute(
        &format!("INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) VALUES (?1, 'system', '1')"),
        [MIGRATION_KEY],
    )?;
    Ok(renew_update_triggers(tx, true)?)
}

/// Undoes [`begin`], if it ran. The run renews all triggers once it is
/// through, but the next migration can fail before that.
pub(crate) fn end(tx: &Transaction<'_>) -> Result<(), DatabaseError> {
    let marked = tx.execute(
        &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
        [MIGRATION_KEY],
    )?;
    if marked > 0 {
        renew_update_triggers(tx, false)?;
    }
    Ok(())
}

/// The clock of a migrated value whose previous clock was `previous`. A
/// value without one never arrived or belongs to an added column: the
/// migration's result is then a default.
fn migrated(previous: Option<&str>) -> String {
    previous
        .and_then(just_above)
        .unwrap_or_else(|| BASELINE_HLC.to_string())
}

/// Registers the SQL functions a migration's update triggers call.
/// `INNOCUOUS`, so a trigger may call them under `trusted_schema=OFF`.
pub(crate) fn register_udfs(conn: &Connection) -> Result<(), DatabaseError> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_INNOCUOUS
        | FunctionFlags::SQLITE_DETERMINISTIC;
    let failed = |name: &str| {
        let step = format!("register {name} function");
        move |source| DatabaseError::SqliteStep { step, source }
    };
    conn.create_scalar_function(MIGRATED_HLC_FUNCTION, 1, flags, |ctx| {
        Ok(migrated(ctx.get::<Option<String>>(0)?.as_deref()))
    })
    .map_err(failed(MIGRATED_HLC_FUNCTION))?;
    conn.create_scalar_function(NEWEST_HLC_FUNCTION, 2, flags, |ctx| {
        let row: String = ctx.get(1)?;
        let columns: Map<String, JsonValue> = ctx
            .get::<Option<String>>(0)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let clocks = columns.values().filter_map(JsonValue::as_str);
        Ok(hlc_max(clocks.chain([row.as_str()]))
            .unwrap_or(&row)
            .to_string())
    })
    .map_err(failed(NEWEST_HLC_FUNCTION))
}
