//! Outbound scanner: reads local CRDT changes from a table since a cursor.
//!
//! Ported from haex-vault's `src-tauri/src/crdt/scanner.rs`, trimmed to
//! the CRDT-generic surface. haex-vault's shared-space whitelists
//! (`SPACE_SCOPED_CRDT_TABLES`, `MEMBERSHIP_SYSTEM_TABLES`), the
//! `is_registered_for_space` register lookup, and the per-space scanners
//! (`scan_space_scoped_tables_for_local_changes` etc.) stay in haex-vault
//! — they belong to the sync-transport tier, which extraction plan §3
//! keeps out of this crate.
//!
//! The consumer decides what to scan and what to filter. The crate ships:
//!
//! - [`scan_dirty_tables`] — list tables the trigger installer marked
//!   dirty.
//! - [`scan_table_for_local_changes`] — read per-column changes since a
//!   cursor from one table, restricted by a [`ScanFilters`] carrying the
//!   optional origin-node, PK allow-list and single-column equality
//!   filters (the filters that need no knowledge of what the data means).
//! - [`paginate_changes`] — pack changes into transaction-HLC groups that
//!   fit a byte budget without splitting a group across pages.
//! - [`ColumnChange`] — the change record.
//!
//! # `sig` is opaque
//!
//! `ColumnChange::sig` is `Option<JsonValue>`: the raw JSON entry
//! from the column-signature map keyed by `column_name` if present, else
//! `None`. The crate does not decode a shape here — consumers with a
//! signature provider decode into their own type. This is what makes the
//! scanner agnostic to haex-vault's per-space `{col: {space: sig}}`
//! nesting vs a consumer that stores `{col: sig}` flat.

mod emit;
mod paginate;
mod resend;
pub(crate) mod row_key;

pub(crate) use paginate::group_bytes;
pub use paginate::{paginate_changes, Paginable};

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::emit::emit_row_changes;
pub(crate) use crate::crdt::scanner::emit::shipped_hlc;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier, ColumnInfo};
use crate::db::core::execute::MAX_CRDT_TRANSACTION_BYTES;
use crate::db::error::DatabaseError;
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashSet;
use uuid::Uuid;

/// The serve-side per-page byte budget for a paginated pull. Sized equal to
/// [`MAX_CRDT_TRANSACTION_BYTES`], the default cap `Database::write` checks a
/// transaction's serialized parameters against, so a page is dimensioned for
/// a transaction at that cap.
///
/// It is not a guarantee that any group fits, in three ways: a group of
/// change records re-serializes more than the write's parameters did; the
/// cap is enforced on the `Database::write` path only, so transactions
/// arriving through `apply_remote_changes` or a raw-connection write using
/// the `current_hlc()` UDF are never size-checked at all; and for a
/// consumer's own [`Paginable`] type the crate has never seen the
/// `Serialize` impl. What guarantees progress regardless is the ≥1 rule in
/// [`paginate_changes`], which emits an over-budget group rather than
/// stalling on it.
pub const PULL_PAGE_BUDGET: usize = MAX_CRDT_TRANSACTION_BYTES;

/// One column-level change ready for outbound transmission by a
/// consumer-defined sync layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnChange {
    pub table_name: String,
    /// JSON string of PK values in schema-declaration order, e.g.
    /// `{"id":"abc-123"}`. See [`scan_table_for_local_changes`] for the
    /// canonical encoding contract.
    pub row_pks: String,
    pub column_name: String,
    /// HLC of the write that set this value. It decides which value wins
    /// and is part of the signed data.
    pub hlc_timestamp: String,
    /// The column's value: NULL, number and TEXT map to the plain JSON
    /// counterpart; a BLOB is the tagged object `{"$blob_hex":"<lowercase
    /// hex>"}` ([`crate::BLOB_HEX_TAG`]), which apply decodes back to a
    /// BLOB.
    pub value: JsonValue,
    pub device_id: String,
    /// The column's signature, as the writing store's
    /// [`crate::signature::SignatureProvider`] made it: its bytes as a
    /// lowercase hex string, forwarded unchanged by every resend. The crate
    /// never decodes it; the receiving provider does. A scan ships every
    /// change with one, and a received change without one is refused
    /// (spec 003).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<JsonValue>,
    /// HLC of the store that ships this change, when it differs from the
    /// change's own HLC: a resend of a column written earlier, possibly by
    /// another store (spec 003). It decides delivery and progress only;
    /// which value wins, and the signature, use `hlc_timestamp`. `None` for
    /// a change shipped by its own write, which is delivered under its own
    /// HLC. See [`ColumnChange::delivery_hlc`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
}

impl ColumnChange {
    /// The HLC this change is delivered under: `delivered_at` if set,
    /// otherwise `hlc_timestamp`. A consumer that stores, relays or pages
    /// changes orders and filters them by this HLC.
    pub fn delivery_hlc(&self) -> &str {
        self.delivered_at.as_deref().unwrap_or(&self.hlc_timestamp)
    }
}

/// Lists tables the trigger installer has marked dirty (see
/// [`crate::crdt::trigger::setup_triggers_for_table`]). Returns the names
/// ordered by ascending `last_modified`, with `table_name` ascending as the
/// tie-breaker.
pub fn scan_dirty_tables(conn: &Connection) -> Result<Vec<String>, DatabaseError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT table_name FROM {TABLE_CRDT_DIRTY_TABLES} ORDER BY last_modified ASC, table_name ASC"
    ))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let out: Vec<String> = rows.collect::<Result<_, _>>()?;
    Ok(out)
}

/// The content-agnostic filters [`scan_table_for_local_changes`] applies.
///
/// All three default to "no restriction", so a full scan is
/// `ScanFilters::default()` and a single restriction is
/// `ScanFilters { column_eq: Some(("tenant_id", id)), ..Default::default() }`.
///
/// `Copy`, because [`scan_table_for_local_changes`] takes it by value and
/// a consumer draining several tables passes the same filters to each.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanFilters<'a> {
    /// When `Some(device)`, emits only columns whose HLC was written by
    /// that device (its UUID, as given to `HlcService`). Use to skip columns freshly applied from remote peers so
    /// they are not pushed back (ping-pong prevention).
    pub origin_node: Option<Uuid>,
    /// When `Some(&set)`, emits only rows whose canonical PK JSON is in
    /// the set. Applied BEFORE parsing the HLC/sig blobs so a large table
    /// with few allow-listed rows pays deserialisation cost only on the
    /// matches. See [`scan_table_for_local_changes`] for the PK JSON
    /// encoding contract the set entries must follow.
    pub row_pks: Option<&'a HashSet<String>>,
    /// When `Some((column, value))`, restricts the scan to rows where
    /// `column` equals `value`. Composes with the scan's `after_hlc`
    /// cursor via `AND`.
    ///
    /// Any column the table actually has is a legal target — including a
    /// PK, a `_no_sync` column, and a CRDT metadata column. Which columns
    /// may be *filtered on* is deliberately independent of which ones get
    /// emitted, so a consumer can scope a scan by bookkeeping that never
    /// travels.
    ///
    /// This cannot be a post-filter on the returned changes: if a row's
    /// filter-column HLC is at or below the cursor, no change is emitted
    /// for that column, so a caller inspecting the result set has nothing
    /// to match the row on. The restriction has to reach the `WHERE`
    /// clause.
    ///
    /// `value` is bound as a SQL parameter; it is never interpolated. The
    /// column NAME is interpolated, so it must pass
    /// [`is_safe_identifier`] — a name that does not is an `Err`, since
    /// "this name cannot be filtered on" is not "no rows matched". If the
    /// table has no column of that name the scan returns no rows at all:
    /// fail closed, because a consumer whose filter target is missing must
    /// not silently receive the whole table.
    ///
    /// The value always binds as TEXT, so matching relies on the column's
    /// type affinity: an INTEGER-affinity column coerces `"5"` and matches
    /// integer `5`, but a no-affinity column holding integer `5` does not
    /// — that scan returns `Ok(vec![])`, indistinguishable from "no such
    /// rows". A NULL filter value is not expressible (`= NULL` never
    /// matches in SQL anyway).
    pub column_eq: Option<(&'a str, &'a str)>,
}

/// Reads per-column changes since `after_hlc` from `table_name`, returning
/// one [`ColumnChange`] per (row, changed column) pair.
///
/// Primary-key columns and `_no_sync` columns are never emitted; the
/// crate's three structural metadata columns carry that suffix, so the same
/// rule covers them. Every other column is emitted. The trigger installer
/// ([`crate::crdt::trigger::setup_triggers_for_table`]) tracks exactly the
/// same columns.
///
/// # Filters
///
/// - `after_hlc` — exclusive lower bound on the per-column HLC. `None`
///   emits every column with a usable HLC (fresh scan / full snapshot).
///   A column ships under its own HLC; one missing from a non-empty
///   column-HLC map ships nothing, and the row-level HLC stands in only
///   for a row whose map is missing or empty (see `emit::shipped_hlc`).
///   Empty-string HLCs are treated as absent.
/// - `filters` — the three content-agnostic row/column restrictions; see
///   [`ScanFilters`] and its fields for the semantics of each.
///
/// # Resends
///
/// After the row changes, the scan emits every column of the table queued
/// for resend whose delivery HLC passes `after_hlc` and, under an origin
/// filter, is that node's. Such a change carries `delivered_at` and the
/// column's value, own HLC and signature as its row holds them now (spec
/// 003). The cursor and the origin filter compare
/// [`ColumnChange::delivery_hlc`], which for a row change is its own HLC.
///
/// # PK JSON encoding
///
/// `row_pks` is a canonical JSON object with keys in **schema-declaration
/// order** (the order [`get_table_schema`] returns PK columns). This
/// matches the wire form used across the CRDT ecosystem — any consumer
/// that maintains a PK allow-list (e.g. from a shared-space register)
/// must produce PK JSON in the same order or `HashSet::contains` will
/// miss composite-PK rows declared in non-alphabetical order like
/// `(col_b, col_a)`.
///
/// PK values use the same encoding as [`ColumnChange::value`], so a BLOB
/// key is spelled `{"id":{"$blob_hex":"deadbeef"}}` — the form the
/// BEFORE-DELETE trigger writes into the delete log as well.
pub fn scan_table_for_local_changes(
    conn: &Connection,
    table_name: &str,
    after_hlc: Option<&str>,
    device_id: &str,
    filters: ScanFilters<'_>,
) -> Result<Vec<ColumnChange>, DatabaseError> {
    // Pre-query sanity: refuse identifier-unsafe input at the boundary, so
    // the error a caller sees for a bad filter name does not depend on the
    // table's shape (same stance as `apply_remote_changes`). The gate needs
    // no schema, and the name is interpolated into the WHERE clause below.
    //
    // Schema membership is NOT this gate: SQLite happily reports a column
    // named `bucket" OR 1=1 OR "bucket_no_sync`, and a `_no_sync` name
    // reaches this filter without passing any other check in the crate —
    // `partition_columns` keeps it out of the SELECT list, and the trigger
    // installer strips the suffix before its own identifier check.
    // Interpolated, such a name turns the restriction into a tautology and
    // ships every row for a value that matches none.
    if let Some((filter_column, _)) = filters.column_eq {
        if !is_safe_identifier(filter_column) {
            return Err(DatabaseError::ValidationError {
                reason: format!(
                    "Unsafe filter column name '{filter_column}' for table '{table_name}'"
                ),
            });
        }
    }

    let schema = get_table_schema(conn, table_name)?;
    if schema.is_empty() {
        return Ok(Vec::new());
    }

    let (pk_columns, data_columns) = partition_columns(&schema);

    if pk_columns.is_empty() {
        return Err(DatabaseError::InvalidTable {
            table: table_name.to_string(),
            reason: "no primary key".to_string(),
        });
    }

    let mut select_columns: Vec<&str> = Vec::new();
    for col in &pk_columns {
        select_columns.push(&col.name);
    }
    for col in &data_columns {
        select_columns.push(&col.name);
    }
    let has_hlc_timestamp = schema.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN);
    let has_column_hlcs = schema.iter().any(|c| c.name == COLUMN_HLCS_COLUMN);
    if !has_hlc_timestamp || !has_column_hlcs {
        let missing_columns: Vec<&str> = [
            (HLC_TIMESTAMP_COLUMN, has_hlc_timestamp),
            (COLUMN_HLCS_COLUMN, has_column_hlcs),
        ]
        .into_iter()
        .filter_map(|(column, present)| (!present).then_some(column))
        .collect();
        return Err(DatabaseError::InvalidTable {
            table: table_name.to_string(),
            reason: format!(
                "missing required CRDT metadata column(s): {}",
                missing_columns.join(", ")
            ),
        });
    }

    select_columns.push(HLC_TIMESTAMP_COLUMN);
    select_columns.push(COLUMN_HLCS_COLUMN);
    let has_column_sigs = schema.iter().any(|c| c.name == COLUMN_SIGS_COLUMN);
    if has_column_sigs {
        select_columns.push(COLUMN_SIGS_COLUMN);
    }

    let column_list: String = select_columns
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");

    // Predicates and their bound values are built together so the `?N`
    // indices always match the parameter vector's order.
    let mut predicates: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();

    if let Some(hlc) = after_hlc {
        // Admit rows whose row-level HLC is absent (NULL) or empty in addition
        // to those strictly newer than the cursor. A corrupt/legacy row can
        // carry an empty row-level HLC while still holding a valid per-column
        // HLC in the column-HLC map; a bare `<row_hlc> > ?` prefilter drops
        // it before the per-column fallback below can emit that valid change,
        // so the row could only ever converge on a full scan. The per-column
        // loop re-checks each HLC against `after_hlc`, so widening here cannot
        // leak stale columns — rows with no usable HLC are still skipped.
        // Only the time part is compared (`>=`, so an equal time lets the row
        // through); the node part decides in the per-column check below.
        params.push(crate::crdt::hlc_order::time_key(hlc).to_string());
        let quoted = format!("\"{HLC_TIMESTAMP_COLUMN}\"");
        predicates.push(format!(
            "({ge} OR {quoted} IS NULL OR {quoted} = '')",
            ge = crate::crdt::hlc_order::sql_time_ge(&quoted, &format!("?{}", params.len()))
        ));
    }

    if let Some((filter_column, filter_value)) = filters.column_eq {
        // The name already passed the identifier gate at the top of the
        // function. Membership is the separate fail-closed rule: an unknown
        // column means "no matching rows", never "the whole table".
        if !schema.iter().any(|c| c.name == filter_column) {
            return Ok(Vec::new());
        }
        params.push(filter_value.to_string());
        predicates.push(format!("\"{filter_column}\" = ?{n}", n = params.len()));
    }

    let where_sql = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };

    let query = format!("SELECT {column_list} FROM \"{table_name}\"{where_sql}");
    let mut stmt = conn.prepare(&query)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> =
        params.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
    let mut rows = stmt.query(param_refs.as_slice())?;

    let mut changes: Vec<ColumnChange> = Vec::new();
    while let Some(row) = rows.next()? {
        emit_row_changes(
            row,
            &select_columns,
            &pk_columns,
            &data_columns,
            table_name,
            after_hlc,
            device_id,
            filters.origin_node,
            filters.row_pks,
            &mut changes,
        )?;
    }
    drop(rows);
    drop(stmt);

    resend::emit_resends(
        conn,
        &resend::TableShape {
            table_name,
            select_columns: &select_columns,
            column_list: &column_list,
            pk_columns: &pk_columns,
            data_columns: &data_columns,
        },
        after_hlc,
        device_id,
        filters,
        &mut changes,
    )?;

    Ok(changes)
}

// -----------------------------------------------------------------------
// Private helpers
// -----------------------------------------------------------------------

/// Splits a table schema into PK columns and syncable data columns.
///
/// Data columns exclude two things:
///
/// - PKs, which identify the row rather than carrying its state.
/// - Any column whose name ends in `_no_sync`: the single rule for "not
///   part of CRDT sync at all", covering both consumer state that must
///   stay on this device and the crate's own three structural metadata
///   columns ([`HLC_TIMESTAMP_COLUMN`], [`COLUMN_HLCS_COLUMN`],
///   [`COLUMN_SIGS_COLUMN`]), whose names carry the suffix. No exception
///   list — see [`crate::crdt::columns`].
///
/// This is the same predicate the trigger installer applies to pick its
/// tracked columns, so what fires a trigger and what ships cannot drift
/// apart. `Database::open` stamps rows written before the HLC existed with
/// a column-HLC entry for exactly these columns.
///
/// [`crate::crdt::apply::apply_remote_changes`] refuses this same set on
/// the way in. The two sets must stay identical: if apply accepted what
/// the scanner withholds, a column that never leaves one device could
/// still be written on another.
pub(crate) fn partition_columns(schema: &[ColumnInfo]) -> (Vec<&ColumnInfo>, Vec<&ColumnInfo>) {
    let pk_columns: Vec<&ColumnInfo> = schema.iter().filter(|c| c.is_pk).collect();
    let data_columns: Vec<&ColumnInfo> = schema
        .iter()
        .filter(|c| !c.is_pk && !c.name.ends_with("_no_sync"))
        .collect();
    (pk_columns, data_columns)
}

#[cfg(test)]
mod tests;
