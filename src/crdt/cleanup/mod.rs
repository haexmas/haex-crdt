//! Delete-log retention and CRDT table statistics.
//!
//! Ported from haex-vault's `src-tauri/src/crdt/cleanup.rs`, trimmed to the
//! CRDT-generic surface. Owner-domain pruning of
//! [`crate::crdt::columns::DELETED_ROWS_TABLE`] is kept; haex-vault's
//! shared-space delete-log and the two anchor-table writes
//! (`haex_space_compaction_anchors`, `haex_vault_settings`) stay in
//! haex-vault — they persist per-space anti-resurrection anchors into
//! haex-vault-owned tables the crate does not know about.
//!
//! Consumers that need an anti-resurrection anchor (see ADR 0002 §6.5)
//! pass a `before_prune` closure to [`cleanup_deleted_rows`]. The closure
//! runs BEFORE the actual DELETE, inside the same transaction, and
//! receives the max HLC of entries about to be pruned. Advancing an
//! anchor after the delete instead would leave a resurrection window on
//! crash-recovery — the crate refuses that shape.

use crate::crdt::columns::{DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc_order;
use crate::crdt::resend;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::table_names::TABLE_CRDT_CONFIGS;
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use uhlc::Timestamp;

// -----------------------------------------------------------------------
// Foreign-key pragma helpers (used by cleanup + apply)
// -----------------------------------------------------------------------

/// RAII guard that turns off `PRAGMA foreign_keys` for the duration of a
/// block and restores its previous state when the guard goes out of scope.
///
/// Use this instead of manual `pragma_update(..., "OFF") ... pragma_update(..., "ON")`
/// pairs: if anything between the calls returns early via `?` the manual
/// version leaves FK checks disabled on a shared `Connection`, silently
/// breaking referential integrity for subsequent queries on the same
/// connection.
pub struct ForeignKeyGuard<'a> {
    conn: &'a Connection,
    was_enabled: bool,
}

impl<'a> ForeignKeyGuard<'a> {
    /// Disables foreign-key enforcement until the returned guard is dropped.
    pub fn disable(conn: &'a Connection) -> Result<Self, rusqlite::Error> {
        let was_enabled = foreign_keys_enabled(conn)?;
        conn.execute("PRAGMA foreign_keys = OFF", [])?;
        Ok(Self { conn, was_enabled })
    }
}

impl Drop for ForeignKeyGuard<'_> {
    fn drop(&mut self) {
        // `Drop` cannot report an error; `with_fk_disabled` is the variant
        // that surfaces a failed restore.
        let _ = restore_foreign_keys(self.conn, self.was_enabled);
    }
}

/// Runs `f` with `PRAGMA foreign_keys` turned off, restoring its previous
/// state when `f` returns — even on `Err` or panic. Use this
/// instead of manual OFF/ON pairs in code paths that open a transaction:
/// `Connection::transaction` requires `&mut`, which conflicts with the
/// RAII guard's shared borrow.
///
/// Generic over the error type so callers can use their own error enum
/// (e.g. [`DatabaseError`]) as long as it implements `From<rusqlite::Error>`.
///
/// Panic-safety: `f` runs under `catch_unwind`. If it panics, the FK
/// pragma state is restored and the original payload is re-raised — without
/// this, a panic inside `f` would leave the shared connection with FK
/// disabled and later non-CRDT queries would silently skip
/// referential-integrity checks.
pub fn with_fk_disabled<R, E, F>(conn: &mut Connection, f: F) -> Result<R, E>
where
    F: FnOnce(&mut Connection) -> Result<R, E>,
    E: From<rusqlite::Error>,
{
    let was_enabled = foreign_keys_enabled(conn).map_err(E::from)?;
    conn.execute("PRAGMA foreign_keys = OFF", [])
        .map_err(E::from)?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn)));
    let restored = restore_foreign_keys(conn, was_enabled);
    match result {
        // A failed restore leaves enforcement off on the shared connection,
        // so it must surface; an error from `f` takes precedence over it.
        Ok(Ok(value)) => restored.map(|()| value).map_err(E::from),
        Ok(Err(error)) => Err(error),
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

// -----------------------------------------------------------------------
// Retention + result types
// -----------------------------------------------------------------------

/// Which delete-log entries [`cleanup_deleted_rows`] should prune.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetentionPolicy {
    /// Prune entries whose HLC time-part is more than `days` older than the
    /// current HLC stored in `haex_crdt_configs_no_sync` under key `hlc_timestamp`.
    /// If no HLC is recorded yet, the pass is a no-op.
    TimeBasedDays { days: u32 },
    /// Hard-delete every delete-log entry with an anchorable, non-NULL HLC.
    /// Entries without an HLC remain until they can be handled safely.
    All,
}

/// Result of a single [`cleanup_deleted_rows`] call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupResult {
    /// Number of rows removed from `haex_deleted_rows`.
    pub rows_deleted: usize,
    /// Max HLC of the entries that were pruned. `None` when the pass was a
    /// no-op (no entries matched the policy).
    pub max_pruned_hlc: Option<String>,
}

// -----------------------------------------------------------------------
// Cleanup entry point
// -----------------------------------------------------------------------

/// Prunes old delete-log entries per `policy`, and the resend entries
/// whose delivery HLC is older than the same cutoff (all of them under
/// [`RetentionPolicy::All`]).
///
/// Runs inside a single transaction. The optional `before_prune` hook
/// runs BEFORE the DELETE inside the same transaction, receiving the max
/// HLC of entries about to be pruned (`None` when the pass would delete
/// nothing). Use it to advance an anti-resurrection anchor into a table
/// the caller owns — advancing after the delete instead would leave a
/// resurrection window on crash-recovery (see haex-vault's ADR 0002 §6.5).
///
/// Foreign-key enforcement is disabled for the duration and its previous state
/// is restored on exit — `haex_deleted_rows` intentionally has no FK back
/// to the source rows, but callers may add their own FK-heavy tables and
/// the cascade path is safer with FK off.
///
/// Consumers who do not need anti-resurrection anchoring pass
/// `|_, _| Ok(())`.
pub fn cleanup_deleted_rows<F>(
    conn: &mut Connection,
    policy: RetentionPolicy,
    before_prune: F,
) -> Result<CleanupResult, DatabaseError>
where
    F: FnOnce(&Transaction, Option<&str>) -> Result<(), DatabaseError>,
{
    with_fk_disabled(conn, |conn| {
        let tx = conn.transaction()?;

        // The hook may update the stored HLC. Fix the cutoff before invoking it
        // so the reported maximum and the DELETE always cover the same rows.
        let cutoff = compute_cutoff(&tx, policy)?;
        let max_pruned_hlc = read_max_prunable_hlc(&tx, policy, cutoff)?;

        before_prune(&tx, max_pruned_hlc.as_deref())?;

        let rows_deleted = match policy {
            RetentionPolicy::All => {
                let sql = format!(
                    "DELETE FROM \"{DELETED_ROWS_TABLE}\" WHERE {HLC_TIMESTAMP_COLUMN} IS NOT NULL"
                );
                tx.execute(&sql, [])?
            }
            RetentionPolicy::TimeBasedDays { .. } => {
                let Some(cutoff) = cutoff else {
                    tx.commit()?;
                    return Ok(CleanupResult {
                        rows_deleted: 0,
                        max_pruned_hlc: None,
                    });
                };
                let sql = format!(
                    "DELETE FROM \"{DELETED_ROWS_TABLE}\" \
                     WHERE {HLC_TIMESTAMP_COLUMN} IS NOT NULL AND {}",
                    hlc_order::sql_time_lt(HLC_TIMESTAMP_COLUMN, "?1")
                );
                tx.execute(&sql, [hlc_order::u64_time_key(cutoff)])?
            }
        };
        // Resend entries age out with the delete log: a peer that is behind
        // by more than the retention gets the delete log's gap anyway.
        resend::prune(&tx, cutoff)?;

        tx.commit()?;
        Ok(CleanupResult {
            rows_deleted,
            max_pruned_hlc,
        })
    })
}

// -----------------------------------------------------------------------
// Stats
// -----------------------------------------------------------------------

/// Snapshot of the CRDT layer's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrdtStats {
    /// Live rows across every CRDT-managed table (identified by the
    /// presence of the row-level HLC column, as
    /// [`crate::discover_crdt_tables`] does), excluding the delete-log table
    /// itself. A `_no_sync` table never carries that column.
    pub live_row_count: i64,
    /// Number of CRDT-managed tables discovered.
    pub crdt_table_count: i64,
    /// Rows currently in `haex_deleted_rows`.
    pub delete_log_row_count: i64,
}

/// Walks `sqlite_master` for CRDT-managed tables and counts live rows plus
/// delete-log entries.
pub fn get_crdt_stats(conn: &Connection) -> Result<CrdtStats, DatabaseError> {
    let mut live_row_count: i64 = 0;
    let mut crdt_table_count: i64 = 0;

    // The same discovery the trigger installer and the stamp pass use. A
    // name filter would disagree with them: LIKE reads `_` as a wildcard,
    // so `'%_no_sync'` also matches a synced table such as `casino_sync`.
    let table_names = discover_crdt_tables(conn)?
        .into_iter()
        .filter(|name| name != DELETED_ROWS_TABLE);

    for table_name in table_names {
        crdt_table_count += 1;
        let count: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM \"{table_name}\""),
            [],
            |row| row.get(0),
        )?;
        live_row_count += count;
    }

    let delete_log_row_count: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM \"{DELETED_ROWS_TABLE}\""),
        [],
        |row| row.get(0),
    )?;

    Ok(CrdtStats {
        live_row_count,
        crdt_table_count,
        delete_log_row_count,
    })
}

// -----------------------------------------------------------------------
// Private helpers
// -----------------------------------------------------------------------

/// Reads the max HLC of entries that would be pruned by `policy`, or
/// `None` if the pass would delete nothing.
fn read_max_prunable_hlc(
    tx: &Transaction,
    policy: RetentionPolicy,
    cutoff: Option<u64>,
) -> Result<Option<String>, DatabaseError> {
    match policy {
        RetentionPolicy::All => {
            let hlc: Option<String> = tx
                .query_row(
                    &format!(
                        "SELECT {HLC_TIMESTAMP_COLUMN} FROM \"{DELETED_ROWS_TABLE}\" \
                         WHERE {HLC_TIMESTAMP_COLUMN} IS NOT NULL \
                         ORDER BY {} \
                         LIMIT 1",
                        hlc_order::sql_order_desc(HLC_TIMESTAMP_COLUMN)
                    ),
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(hlc)
        }
        RetentionPolicy::TimeBasedDays { .. } => {
            let Some(cutoff) = cutoff else {
                return Ok(None);
            };
            let hlc: Option<String> = tx
                .query_row(
                    &format!(
                        "SELECT {HLC_TIMESTAMP_COLUMN} FROM \"{DELETED_ROWS_TABLE}\" \
                         WHERE {HLC_TIMESTAMP_COLUMN} IS NOT NULL \
                           AND {} \
                         ORDER BY {} \
                         LIMIT 1",
                        hlc_order::sql_time_lt(HLC_TIMESTAMP_COLUMN, "?1"),
                        hlc_order::sql_order_desc(HLC_TIMESTAMP_COLUMN)
                    ),
                    [hlc_order::u64_time_key(cutoff)],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(hlc)
        }
    }
}

/// For `TimeBasedDays`: computes the cutoff HLC time-part from the
/// current HLC in `haex_crdt_configs_no_sync`. Returns `None` when no HLC has
/// been recorded yet or when the policy is [`RetentionPolicy::All`].
///
/// The cutoff is a `u64` time, not an SQLite integer: SQLite integers are
/// signed 64-bit and would stop working in 2038. Bind
/// [`hlc_order::u64_time_key`] of it to [`hlc_order::sql_time_lt`] to compare.
///
/// Exposed publicly so consumers that need to prune a separate delete-log
/// under the same policy (e.g. haex-vault's shared-space log) reuse the
/// exact cutoff the crate is about to DELETE against, keeping the two
/// prunes in lockstep instead of relying on a duplicated formula.
pub fn compute_cutoff(
    tx: &Transaction,
    policy: RetentionPolicy,
) -> Result<Option<u64>, DatabaseError> {
    let days = match policy {
        RetentionPolicy::TimeBasedDays { days } => days,
        RetentionPolicy::All => return Ok(None),
    };

    let current_hlc_str: Option<String> = tx
        .query_row(
            &format!("SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1 AND type = 'hlc'"),
            ["hlc_timestamp"],
            |row| row.get(0),
        )
        .optional()?;
    let Some(current_hlc_str) = current_hlc_str else {
        return Ok(None);
    };

    let current_timestamp =
        Timestamp::from_str(&current_hlc_str).map_err(|e| DatabaseError::InvalidHlc {
            reason: format!("cleanup: invalid HLC in config '{current_hlc_str}': {e:?}"),
        })?;

    Ok(Some(compute_cutoff_hlc_num(
        current_timestamp.get_time().as_u64(),
        days,
    )))
}

/// NTP64 units in one day. An HLC time is uhlc's `NTP64`: whole seconds in
/// the upper 32 bits and the fraction of a second in the lower 32, so one
/// second is `2^32` units, not a billion.
const NTP64_UNITS_PER_DAY: u64 = 86_400 << 32;

/// Converts a current HLC time and retention window into the cutoff time.
fn compute_cutoff_hlc_num(current_hlc_num: u64, retention_days: u32) -> u64 {
    let retention = u64::from(retention_days).saturating_mul(NTP64_UNITS_PER_DAY);
    current_hlc_num.saturating_sub(retention)
}

/// Rows without a parent, counted per child table, parent table and the
/// ordered child-to-parent column mapping of the foreign key, as
/// `PRAGMA foreign_key_check` reports them.
///
/// The column mapping, not the foreign key id, identifies a constraint across
/// schema rebuilds: SQLite numbers foreign keys by their place in the table's
/// definition, so adding one renumbers the others.
pub(crate) type ForeignKeyViolations =
    BTreeMap<(String, String, Vec<(Option<String>, Option<String>)>), usize>;

/// Counts the rows without a parent in the whole database. Taken before a
/// write that changes the schema, it is the baseline of
/// [`foreign_key_check`].
pub(crate) fn foreign_key_violations(
    conn: &Connection,
) -> Result<ForeignKeyViolations, DatabaseError> {
    let mut statement =
        conn.prepare("SELECT \"table\", parent, fkid FROM pragma_foreign_key_check")?;
    let mut rows = statement.query([])?;
    let mut raw_violations = BTreeMap::new();
    while let Some(row) = rows.next()? {
        *raw_violations
            .entry((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
            .or_insert(0usize) += 1;
    }
    drop(rows);
    drop(statement);

    let mut foreign_key_columns = BTreeMap::new();
    let mut violations = ForeignKeyViolations::new();
    for ((table, parent, foreign_key_id), count) in raw_violations {
        let cache_key = (table.clone(), foreign_key_id);
        if !foreign_key_columns.contains_key(&cache_key) {
            let mut columns = conn.prepare(
                "SELECT \"from\", \"to\" \
                 FROM pragma_foreign_key_list(?1) \
                 WHERE id = ?2 ORDER BY seq",
            )?;
            let mapping = columns
                .query_map(rusqlite::params![table, foreign_key_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<Result<Vec<(Option<String>, Option<String>)>, _>>()?;
            foreign_key_columns.insert(cache_key.clone(), mapping);
        }
        let mapping = foreign_key_columns[&cache_key].clone();
        let violation_count = violations.entry((table, parent, mapping)).or_default();
        // SQLite reports the same orphan once per matching foreign key. Two
        // constraints with the same column mapping have the same orphan set,
        // so count that set once even if a rebuild adds a duplicate constraint.
        *violation_count = (*violation_count).max(count);
    }
    Ok(violations)
}

/// Fails with [`DatabaseError::ForeignKeyCheckFailed`], naming the child
/// tables, when the transaction left more rows without a parent in a child
/// table, parent table and foreign key than `before` counted. The partner of
/// [`with_fk_disabled`] for writes that change the schema: with enforcement
/// off, this is what still refuses a row the write orphaned.
///
/// Rows that were already orphaned do not count: a sync applies remote
/// changes with foreign keys off, so a store can hold such rows, and failing
/// on them would refuse every later migration and keep the store from
/// opening. Counts, not row ids, are compared, because a table rebuild gives
/// the copied rows new row ids.
pub(crate) fn foreign_key_check(
    tx: &Transaction,
    before: &ForeignKeyViolations,
) -> Result<(), DatabaseError> {
    let tables: BTreeSet<String> = foreign_key_violations(tx)?
        .into_iter()
        .filter(|(key, count)| *count > before.get(key).copied().unwrap_or(0))
        .map(|((table, _parent, _mapping), _)| table)
        .collect();
    if tables.is_empty() {
        return Ok(());
    }
    Err(DatabaseError::ForeignKeyCheckFailed {
        tables: tables.into_iter().collect(),
    })
}

/// Returns whether SQLite foreign-key enforcement is currently enabled.
fn foreign_keys_enabled(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
        .map(|value| value != 0)
}

/// Restores SQLite foreign-key enforcement to a previously captured state.
fn restore_foreign_keys(conn: &Connection, enabled: bool) -> Result<(), rusqlite::Error> {
    let pragma = if enabled {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    };
    conn.execute(pragma, []).map(|_| ())
}

#[cfg(test)]
mod tests;
