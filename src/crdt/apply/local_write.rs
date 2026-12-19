//! Cells this store writes as its own write while it applies a remote
//! batch: stamped newer than what it has seen, queued for the next scan and
//! signed, so the write reaches and verifies on every store.
//!
//! Writes of one transaction that must travel together share one
//! [`LocalStamp`]: the scanner and the hold machinery keep changes of one
//! delivery HLC in one group.

use rusqlite::types::Value as SqlValue;
use rusqlite::{ToSql, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{hlc_max, HlcService};
use crate::crdt::resend;
use crate::crdt::sign::commit::sign_stored_columns;
use crate::crdt::sign::pending::PendingColumn;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;

/// The HLCs a local write is made under: `stamp` for its cells, `delivery`
/// for the scan that ships them.
pub(super) struct LocalStamp {
    pub stamp: String,
    pub delivery: String,
}

impl LocalStamp {
    /// A stamp newer than `newest_seen`, and a delivery HLC after it.
    pub(super) fn after(
        tx: &Transaction<'_>,
        hlc_service: &HlcService,
        newest_seen: &str,
    ) -> Result<Self> {
        let stamp = hlc_service
            .timestamp_after_and_persist(tx, newest_seen)
            .map_err(DatabaseError::from)?
            .to_string();
        let delivery = hlc_service
            .new_timestamp_and_persist(tx)
            .map_err(DatabaseError::from)?
            .to_string();
        Ok(LocalStamp { stamp, delivery })
    }

    /// A stamp from this store's clock, as an ordinary local write gets
    /// it, but newer than `newest_seen` even if that is ahead of the clock.
    pub(super) fn now_after(
        tx: &Transaction<'_>,
        hlc_service: &HlcService,
        newest_seen: &str,
    ) -> Result<Self> {
        hlc_service
            .advance_past_remote(newest_seen)
            .map_err(DatabaseError::from)?;
        let next = || -> Result<String> {
            Ok(hlc_service
                .new_timestamp_and_persist(tx)
                .map_err(DatabaseError::from)?
                .to_string())
        };
        let stamp = next()?;
        let delivery = next()?;
        Ok(LocalStamp { stamp, delivery })
    }
}

/// The stored row a local write changes.
pub(super) struct LocalRow<'a> {
    pub table_name: &'a str,
    /// Canonical row key, as the resend queue and the signatures name it.
    pub row_key: &'a str,
    /// Selects the row, with `pk_values` bound to its placeholders.
    pub where_clause: &'a str,
    pub pk_values: &'a [JsonValue],
    /// The row HLC it holds now.
    pub row_hlc: &'a str,
    pub has_sigs_column: bool,
}

/// Sets `cells` of `row` to their values under `stamp`: raises the row HLC
/// to the stamp if it is newer, sets the stamp as the HLC of exactly those
/// columns, marks the table for the next scan, queues each cell for resend
/// under the delivery HLC and signs the cells with `signer`.
pub(super) fn write_local_cells(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    row: &LocalRow<'_>,
    cells: &[(String, SqlValue)],
    stamp: &LocalStamp,
) -> Result<()> {
    set_and_stamp(tx, row, cells, &stamp.stamp)?;
    for (column, _) in cells {
        resend::queue_local_write(tx, row.table_name, row.row_key, column, &stamp.delivery)?;
    }
    if row.has_sigs_column {
        sign_stored_columns(
            tx,
            signer,
            cells.iter().map(|(column, _)| PendingColumn {
                table: row.table_name.to_string(),
                row_key: row.row_key.to_string(),
                column: column.clone(),
            }),
        )?;
    }
    Ok(())
}

/// Writes `cells` and their HLC `stamp` into `row` and marks the table
/// dirty. The signatures are written after.
fn set_and_stamp(
    tx: &Transaction<'_>,
    row: &LocalRow<'_>,
    cells: &[(String, SqlValue)],
    stamp: &str,
) -> Result<()> {
    let row_hlc = hlc_max(
        [stamp, row.row_hlc]
            .into_iter()
            .filter(|hlc| !hlc.is_empty()),
    )
    .unwrap_or(stamp);
    // `?1` is the row HLC and `?2` the stamp; the cells' values follow,
    // and the bare `?` of the WHERE clause number on after them.
    let set: String = cells
        .iter()
        .enumerate()
        .map(|(i, (column, _))| format!("\"{column}\" = ?{}, ", i + 3))
        .collect();
    let paths: String = cells
        .iter()
        .map(|(column, _)| format!(", '$.{column}', ?2"))
        .collect();
    let sql = format!(
        "UPDATE \"{}\" SET {set}{HLC_TIMESTAMP_COLUMN} = ?1, \
         {COLUMN_HLCS_COLUMN} = json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'){paths}) \
         WHERE {}",
        row.table_name, row.where_clause
    );
    let pk_params = ValueConverter::convert_params(row.pk_values)?;
    let mut params: Vec<&dyn ToSql> = vec![&row_hlc, &stamp];
    params.extend(cells.iter().map(|(_, value)| value as &dyn ToSql));
    params.extend(pk_params.iter().map(|v| v as &dyn ToSql));
    let changed = tx.execute(&sql, params.as_slice())?;
    if changed != 1 {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "local write expected to update one row in '{}' but updated {changed}",
                row.table_name
            ),
        }
        .into());
    }
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
             VALUES (?1, datetime('now')) \
             ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
        ),
        [row.table_name],
    )?;
    Ok(())
}
