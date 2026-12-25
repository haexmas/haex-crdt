//! Reads and writes of [`TABLE_RESEND`].

use rusqlite::{params, Connection, Transaction};

use crate::crdt::hlc::{compare_hlc_strings, hlc_is_newer, HlcService};
use crate::crdt::hlc_order;
use crate::db::error::DatabaseError;
use crate::table_names::{TABLE_CRDT_DIRTY_TABLES, TABLE_RESEND};

/// One queued column of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The row's canonical key, as the scanner ships it.
    pub row_key: String,
    pub column: String,
    /// The delivery HLC of this store the column ships under.
    pub delivered_at: String,
}

/// Refreshes an existing resend entry after a local write whose causal HLC
/// can be older than this store's persisted cursor. Its delivery marker must
/// pass that cursor so incremental scans still ship the current cell.
pub(crate) fn queue_local_write(
    conn: &Connection,
    table: &str,
    row_key: &str,
    column: &str,
    delivered_at: &str,
) -> Result<bool, DatabaseError> {
    let scheduled = conn.execute(
        &format!(
            "INSERT INTO {TABLE_RESEND} \
                 (table_name, row_pks, column_name, delivered_at, kept_against) \
             VALUES (?1, ?2, ?3, ?4, NULL) \
             ON CONFLICT (table_name, row_pks, column_name) DO UPDATE SET \
                 delivered_at = excluded.delivered_at"
        ),
        params![table, row_key, column, delivered_at],
    )?;
    if scheduled > 0 {
        conn.execute(
            &format!(
                "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
                 VALUES (?1, datetime('now')) \
                 ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
            ),
            [table],
        )?;
    }
    Ok(scheduled > 0)
}

/// Queues a resend caused by keeping a row against a delete. The last delete
/// HLC is recorded so a replay does not queue it again, while a later delete
/// moves it to a new delivery stamp. That stamp is newer than the delete, so
/// the deleting store can receive the row again.
pub(crate) fn queue_kept_against(
    conn: &Connection,
    table: &str,
    row_key: &str,
    column: &str,
    delivered_at: &str,
    kept_against: Option<&str>,
) -> Result<bool, DatabaseError> {
    use rusqlite::OptionalExtension;

    if let Some(delete_hlc) = kept_against {
        let earlier: Option<Option<String>> = conn
            .query_row(
                &format!(
                    "SELECT kept_against FROM {TABLE_RESEND} \
                     WHERE table_name = ?1 AND row_pks = ?2 AND column_name = ?3"
                ),
                params![table, row_key, column],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(Some(earlier)) = earlier {
            if !hlc_is_newer(delete_hlc, &earlier) {
                return Ok(false);
            }
        }
    }
    let scheduled = conn.execute(
        &format!(
            "INSERT INTO {TABLE_RESEND} \
                 (table_name, row_pks, column_name, delivered_at, kept_against) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (table_name, row_pks, column_name) DO UPDATE SET \
                 delivered_at = excluded.delivered_at, kept_against = excluded.kept_against \
             WHERE excluded.kept_against IS NOT NULL"
        ),
        params![table, row_key, column, delivered_at, kept_against],
    )?;
    if scheduled > 0 {
        conn.execute(
            &format!(
                "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
                 VALUES (?1, datetime('now')) \
                 ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
            ),
            [table],
        )?;
    }
    Ok(scheduled > 0)
}

/// The delivery HLC a column of a row is queued under, if it is.
pub(crate) fn delivery_of(
    conn: &Connection,
    table: &str,
    row_key: &str,
    column: &str,
) -> Result<Option<String>, DatabaseError> {
    use rusqlite::OptionalExtension;

    Ok(conn
        .prepare_cached(&format!(
            "SELECT delivered_at FROM {TABLE_RESEND} \
             WHERE table_name = ?1 AND row_pks = ?2 AND column_name = ?3"
        ))?
        .query_row(params![table, row_key, column], |row| row.get(0))
        .optional()?)
}

/// The queued columns of `table` whose delivery HLC is newer than `after`
/// (all of them for `None`), in delivery-HLC order. An entry that has none yet
/// is not due.
pub(crate) fn due(
    conn: &Connection,
    table: &str,
    after: Option<&str>,
) -> Result<Vec<Entry>, DatabaseError> {
    // The SQL bound compares the time part only (an equal time passes);
    // the exact HLC comparison below decides.
    let mut sql = format!(
        "SELECT row_pks, column_name, delivered_at FROM {TABLE_RESEND} \
         WHERE table_name = ?1 AND delivered_at <> ''"
    );
    let mut bound: Vec<&str> = vec![table];
    if let Some(after) = after {
        sql.push_str(&format!(
            " AND {}",
            hlc_order::sql_time_ge("delivered_at", "?2")
        ));
        bound.push(hlc_order::time_key(after));
    }
    let mut stmt = conn.prepare(&sql)?;
    let mut entries: Vec<Entry> = stmt
        .query_map(rusqlite::params_from_iter(bound), |row| {
            Ok(Entry {
                row_key: row.get(0)?,
                column: row.get(1)?,
                delivered_at: row.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    if let Some(after) = after {
        entries.retain(|entry| hlc_is_newer(&entry.delivered_at, after));
    }
    entries.sort_by(|a, b| {
        compare_hlc_strings(&a.delivered_at, &b.delivered_at)
            .then_with(|| a.row_key.cmp(&b.row_key))
            .then_with(|| a.column.cmp(&b.column))
    });
    Ok(entries)
}

/// Gives every entry queued without a delivery HLC a new one, one per row,
/// and marks its table dirty. Migrations queue such entries (spec 014).
pub(crate) fn assign_deliveries(tx: &Transaction, hlc: &HlcService) -> Result<(), DatabaseError> {
    let rows = tx
        .prepare(&format!(
            "SELECT DISTINCT table_name, row_pks FROM {TABLE_RESEND} WHERE delivered_at = ''"
        ))?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<(String, String)>, _>>()?;
    if rows.is_empty() {
        return Ok(());
    }
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
             SELECT DISTINCT table_name, datetime('now') FROM {TABLE_RESEND} \
             WHERE delivered_at = '' \
             ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
        ),
        [],
    )?;
    let mut assign = tx.prepare(&format!(
        "UPDATE {TABLE_RESEND} SET delivered_at = ?1 \
         WHERE table_name = ?2 AND row_pks = ?3 AND delivered_at = ''"
    ))?;
    let mut last = None;
    for (table, row_key) in rows {
        let stamp = hlc.new_timestamp()?;
        assign.execute(params![stamp.to_string(), table, row_key])?;
        last = Some(stamp);
    }
    if let Some(stamp) = last {
        HlcService::persist_timestamp(tx, &stamp)?;
    }
    Ok(())
}

/// Removes every queued column of row `row_key` in `table`: a deleted row
/// has nothing to resend. Returns the number of entries removed.
pub(crate) fn remove_row(
    conn: &Connection,
    table: &str,
    row_key: &str,
) -> Result<usize, DatabaseError> {
    Ok(conn.execute(
        &format!("DELETE FROM {TABLE_RESEND} WHERE table_name = ?1 AND row_pks = ?2"),
        params![table, row_key],
    )?)
}

/// Removes the entries the retention cleanup no longer keeps: those whose
/// delivery HLC's time is below `cutoff` (a value of
/// [`hlc_order::u64_time_key`]), or every entry for `None`. Returns the
/// number removed.
pub(crate) fn prune(conn: &Connection, cutoff: Option<u64>) -> Result<usize, DatabaseError> {
    Ok(match cutoff {
        Some(cutoff) => conn.execute(
            &format!(
                "DELETE FROM {TABLE_RESEND} WHERE {}",
                hlc_order::sql_time_lt("delivered_at", "?1")
            ),
            [hlc_order::u64_time_key(cutoff)],
        )?,
        None => conn.execute(&format!("DELETE FROM {TABLE_RESEND}"), [])?,
    })
}
