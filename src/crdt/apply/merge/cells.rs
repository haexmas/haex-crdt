//! The cells of one row as a merge reads them, lays one row over another and
//! writes the result, with the triggers off.

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value as JsonValue;

use super::fan_out::{local_columns, quoted, Key};
use crate::crdt::apply::delete_propagation::insert_suppressed_by_deletes;
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::row::{cell_hlcs, cell_wins, data_columns, parse_column_hlcs};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::hlc_max;
use crate::crdt::trigger::ColumnInfo;
use crate::db::core::ValueConverter;
use crate::error::Result;

#[derive(Clone, PartialEq)]
pub(super) struct Cells {
    /// The data and device-local columns' values.
    pub values: BTreeMap<String, SqlValue>,
    /// The column HLCs, a legacy row's row HLC spelled out.
    pub hlcs: Key,
    pub row_hlc: String,
}

impl Cells {
    /// The cells of row `key` of `table`, `None` if there is no such row.
    pub(super) fn read(
        tx: &Transaction<'_>,
        table: &str,
        schema: &[ColumnInfo],
        key: &Key,
    ) -> Result<Option<Cells>> {
        let Some((where_clause, pk_values)) = build_pk_where_from_map(key) else {
            return Ok(None);
        };
        let data = data_columns(schema);
        let columns: Vec<&str> = data.iter().copied().chain(local_columns(schema)).collect();
        let select: String = columns.iter().map(|c| format!("\"{c}\", ")).collect();
        let params = ValueConverter::convert_params(&pk_values)?;
        let stored = tx
            .query_row(
                &format!(
                    "SELECT {select}COALESCE({HLC_TIMESTAMP_COLUMN}, ''), {COLUMN_HLCS_COLUMN} \
                     FROM \"{table}\" WHERE {where_clause}"
                ),
                rusqlite::params_from_iter(params.iter()),
                |row| {
                    let values = columns
                        .iter()
                        .enumerate()
                        .map(|(i, column)| Ok((column.to_string(), row.get(i)?)))
                        .collect::<rusqlite::Result<BTreeMap<_, SqlValue>>>()?;
                    Ok((
                        values,
                        row.get::<_, String>(columns.len())?,
                        row.get::<_, Option<String>>(columns.len() + 1)?,
                    ))
                },
            )
            .optional()?;
        let Some((values, row_hlc, map)) = stored else {
            return Ok(None);
        };
        let map = parse_column_hlcs(map.as_deref(), table)?;
        Ok(Some(Cells {
            hlcs: cell_hlcs(&data, &row_hlc, map),
            values,
            row_hlc,
        }))
    }

    /// The HLC of `column`'s cell; key and device-local columns have none.
    pub(super) fn hlc(&self, column: &str) -> Option<&str> {
        self.hlcs
            .get(column)
            .and_then(JsonValue::as_str)
            .filter(|hlc| !hlc.is_empty())
    }

    /// The columns holding a cell of their own HLC.
    pub(super) fn stamped(&self) -> Vec<String> {
        self.values
            .keys()
            .filter(|column| self.hlc(column).is_some())
            .cloned()
            .collect()
    }

    /// The newest HLC among the cells.
    pub(super) fn newest(&self) -> &str {
        hlc_max(self.values.keys().filter_map(|column| self.hlc(column))).unwrap_or_default()
    }

    /// Takes each cell of `source` newer than this row's, with its HLC, and
    /// `source`'s device-local values if `adopt_local`. Returns the columns
    /// of the cells taken.
    pub(super) fn overlay(&mut self, source: &Cells, adopt_local: bool) -> Vec<String> {
        let mut moving = Vec::new();
        for (column, value) in &source.values {
            let Some(hlc) = source.hlc(column) else {
                if adopt_local && column.ends_with("_no_sync") {
                    self.values.insert(column.clone(), value.clone());
                }
                continue;
            };
            let wins = self.hlc(column).is_none_or(|stored| {
                let kept = self.values.get(column).unwrap_or(&SqlValue::Null);
                cell_wins(hlc, value, stored, kept)
            });
            if wins {
                self.values.insert(column.clone(), value.clone());
                self.hlcs.insert(column.clone(), JsonValue::from(hlc));
                moving.push(column.clone());
            }
        }
        if !moving.is_empty() {
            self.row_hlc = hlc_max(
                moving
                    .iter()
                    .filter_map(|column| source.hlc(column))
                    .chain(Some(self.row_hlc.as_str()).filter(|hlc| !hlc.is_empty())),
            )
            .unwrap_or_default()
            .to_string();
        }
        moving
    }

    /// Writes these cells to row `key`, which holds `stored`: inserts the
    /// row without one, else updates what differs.
    pub(super) fn write(
        &self,
        tx: &Transaction<'_>,
        table: &str,
        key: &Key,
        stored: Option<&Cells>,
    ) -> Result<()> {
        let changed: Vec<(&str, &SqlValue)> = self
            .values
            .iter()
            .filter(|(column, value)| {
                stored.is_none_or(|stored| stored.values.get(*column) != Some(*value))
            })
            .map(|(column, value)| (column.as_str(), value))
            .collect();
        let mut columns: Vec<&str> = changed.iter().map(|(column, _)| *column).collect();
        columns.extend([HLC_TIMESTAMP_COLUMN, COLUMN_HLCS_COLUMN]);
        let mut params: Vec<SqlValue> = changed.iter().map(|(_, value)| (*value).clone()).collect();
        params.push(SqlValue::Text(self.row_hlc.clone()));
        params.push(SqlValue::Text(
            JsonValue::Object(self.hlcs.clone()).to_string(),
        ));
        let key_values: Vec<JsonValue> = key.values().cloned().collect();
        let sql = if stored.is_none() {
            columns.extend(key.keys().map(String::as_str));
            params.extend(ValueConverter::convert_params(&key_values)?);
            let placeholders = (1..=columns.len())
                .map(|n| format!("?{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "INSERT INTO \"{table}\" ({}) VALUES ({placeholders})",
                quoted(&columns)
            )
        } else {
            let Some((where_clause, pk_values)) = build_pk_where_from_map(key) else {
                return Ok(());
            };
            let set = columns
                .iter()
                .enumerate()
                .map(|(n, column)| format!("\"{column}\" = ?{}", n + 1))
                .collect::<Vec<_>>()
                .join(", ");
            // The bare `?` of the key's `WHERE` number on after the cells.
            params.extend(ValueConverter::convert_params(&pk_values)?);
            format!("UPDATE \"{table}\" SET {set} WHERE {where_clause}")
        };
        tx.execute(&sql, rusqlite::params_from_iter(params.iter()))?;
        Ok(())
    }
}

/// Whether a delete of row `key` of `table` shadows a row whose newest
/// cell is at `newest`.
pub(super) fn shadowed(tx: &Transaction<'_>, table: &str, key: &Key, newest: &str) -> Result<bool> {
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT row_pks, {HLC_TIMESTAMP_COLUMN} FROM {DELETED_ROWS_TABLE} \
         WHERE table_name = ?1 AND {HLC_TIMESTAMP_COLUMN} IS NOT NULL"
    ))?;
    let deletes: Vec<(Key, String)> = stmt
        .query_map([table], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?
        .filter_map(|row| {
            let (pks, hlc) = row.ok()?;
            Some((serde_json::from_str(&pks).ok()?, hlc))
        })
        .collect();
    Ok(insert_suppressed_by_deletes(key, newest, &deletes))
}
