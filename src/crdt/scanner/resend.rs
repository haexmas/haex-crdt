//! The resend half of [`super::scan_table_for_local_changes`]: the queued
//! columns of a table whose delivery HLC passes the cursor, shipped as
//! their rows hold them now (spec 003, R9).

use std::collections::HashMap;

use rusqlite::Connection;

use crate::crdt::hlc::hlc_is_from_node;
use crate::crdt::resend;
use crate::crdt::scanner::emit::StoredRow;
use crate::crdt::scanner::row_key::row_key_filter;
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::crdt::trigger::ColumnInfo;
use crate::db::error::DatabaseError;

/// What a resend scan of one table needs from the row scan.
pub(super) struct TableShape<'a> {
    pub table_name: &'a str,
    pub select_columns: &'a [&'a str],
    pub column_list: &'a str,
    pub pk_columns: &'a [&'a ColumnInfo],
    pub data_columns: &'a [&'a ColumnInfo],
}

/// Appends to `out` every queued column of the table whose delivery HLC is
/// newer than `after_hlc` and, under an origin filter, is this node's.
///
/// The cursor and the origin filter look at the delivery HLC only: a
/// resent column keeps its own HLC, usually another store's. The column
/// ships with its value, HLC and signature as its row holds them now, so a
/// newer write that replaced the queued one is forwarded the same way. A
/// row that is gone, fails the filters, or no longer has the column or an
/// HLC for it ships nothing for the entry.
pub(super) fn emit_resends(
    conn: &Connection,
    shape: &TableShape<'_>,
    after_hlc: Option<&str>,
    device_id: &str,
    filters: ScanFilters<'_>,
    out: &mut Vec<ColumnChange>,
) -> Result<(), DatabaseError> {
    let mut entries = resend::due(conn, shape.table_name, after_hlc)?;
    if let Some(node) = filters.origin_node {
        entries.retain(|entry| hlc_is_from_node(&entry.delivered_at, &node));
    }
    if let Some(wanted) = filters.row_pks {
        entries.retain(|entry| wanted.contains(&entry.row_key));
    }
    if entries.is_empty() {
        return Ok(());
    }

    let mut rows: HashMap<String, Option<StoredRow<'_>>> = HashMap::new();
    for entry in entries {
        if !shape.data_columns.iter().any(|c| c.name == entry.column) {
            continue;
        }
        if !rows.contains_key(&entry.row_key) {
            let row = read_row(conn, shape, &entry.row_key, filters)?;
            rows.insert(entry.row_key.clone(), row);
        }
        let Some(Some(row)) = rows.get(&entry.row_key) else {
            continue;
        };
        let Some(hlc) = row.shipped_hlc(&entry.column) else {
            continue;
        };
        out.push(row.change(&entry.column, hlc, device_id, Some(entry.delivered_at))?);
    }
    Ok(())
}

/// Reads row `row_key` with the scan's columns, under the scan's
/// column-equality filter; `None` if no such row passes.
fn read_row<'a>(
    conn: &Connection,
    shape: &TableShape<'a>,
    row_key: &str,
    filters: ScanFilters<'_>,
) -> Result<Option<StoredRow<'a>>, DatabaseError> {
    // A key this store cannot select by was not queued by it.
    let Ok((where_clause, mut params)) = row_key_filter(shape.table_name, row_key) else {
        return Ok(None);
    };
    let mut sql = format!(
        "SELECT {} FROM \"{}\" WHERE {where_clause}",
        shape.column_list, shape.table_name
    );
    if let Some((column, value)) = filters.column_eq {
        sql.push_str(&format!(" AND \"{column}\" = ?"));
        params.push(rusqlite::types::Value::Text(value.to_string()));
    }
    let mut stmt = conn.prepare(&sql)?;
    let mut found = stmt.query(rusqlite::params_from_iter(params.iter()))?;
    let Some(row) = found.next()? else {
        return Ok(None);
    };
    StoredRow::read(
        row,
        shape.select_columns,
        shape.pk_columns,
        shape.table_name,
        None,
    )
}
