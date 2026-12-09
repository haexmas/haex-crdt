//! Reading the rows of one batch of the signature upgrade pass.

use rusqlite::Transaction;
use serde_json::{Map, Value as JsonValue};

use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::shipped_hlc;
use crate::crdt::trigger::ColumnInfo;
use crate::db::core::{convert_value_ref_to_json, ValueConverter};
use crate::db::error::DatabaseError;
use crate::error::Result;

/// One row as the pass reads it: its key, the columns a scan ships, each
/// with its HLC and value, and the signatures the row stores.
pub(super) struct RowToSign {
    pub row_key: String,
    pub columns: Vec<(String, String, JsonValue)>,
    pub sigs: Map<String, JsonValue>,
}

/// The names of `table`'s primary-key columns, in the key's order, so a
/// batch reads along the key's index.
pub(super) fn key_order(tx: &Transaction<'_>, table: &str) -> Result<Vec<String>> {
    let mut stmt = tx
        .prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")
        .map_err(DatabaseError::from)?;
    let names = stmt
        .query_map([table], |r| r.get(0))
        .map_err(DatabaseError::from)?
        .collect::<std::result::Result<Vec<String>, _>>()
        .map_err(DatabaseError::from)?;
    Ok(names)
}

/// Up to `limit` rows of `table` after the key `after` (from the first for
/// `None`), in the key's order, with the columns a scan ships by the
/// scanner's rule ([`shipped_hlc`]), and the key of the last one.
/// `key_columns` are in the key's order, which the batches follow;
/// `schema_key_columns` are the same columns in the table's order, which a
/// row key is spelled in, as the scanner spells it, so its signature
/// verifies against the key the scan ships.
pub(super) fn read_rows(
    tx: &Transaction<'_>,
    table: &str,
    key_columns: &[String],
    schema_key_columns: &[&ColumnInfo],
    data_columns: &[&ColumnInfo],
    after: Option<&[JsonValue]>,
    limit: usize,
) -> Result<(Vec<RowToSign>, Option<Vec<JsonValue>>)> {
    let quoted: Vec<String> = key_columns.iter().map(|c| format!("\"{c}\"")).collect();
    let selected: Vec<String> = quoted
        .iter()
        .cloned()
        .chain(data_columns.iter().map(|c| format!("\"{}\"", c.name)))
        .chain([
            format!("\"{HLC_TIMESTAMP_COLUMN}\""),
            format!("\"{COLUMN_HLCS_COLUMN}\""),
            format!("\"{COLUMN_SIGS_COLUMN}\""),
        ])
        .collect();
    let mut sql = format!("SELECT {} FROM \"{table}\"", selected.join(", "));
    let mut bound = Vec::new();
    if let Some(after) = after {
        let marks: Vec<String> = (1..=after.len()).map(|i| format!("?{i}")).collect();
        sql.push_str(&format!(
            " WHERE ({}) > ({})",
            quoted.join(", "),
            marks.join(", ")
        ));
        for value in after {
            bound.push(ValueConverter::json_to_rusqlite_value(value)?);
        }
    }
    sql.push_str(&format!(" ORDER BY {} LIMIT {limit}", quoted.join(", ")));
    let mut stmt = tx.prepare(&sql).map_err(DatabaseError::from)?;
    let mut found = stmt
        .query(rusqlite::params_from_iter(bound.iter()))
        .map_err(DatabaseError::from)?;
    let mut rows = Vec::new();
    let mut last = None;
    let data_start = key_columns.len();
    let hlc_index = data_start + data_columns.len();
    while let Some(row) = found.next().map_err(DatabaseError::from)? {
        let mut key_values = Vec::with_capacity(key_columns.len());
        for i in 0..data_start {
            key_values.push(convert_value_ref_to_json(row.get_ref(i)?)?);
        }
        let row_key = row_key_json(schema_key_columns.iter().map(|column| {
            let at = key_columns
                .iter()
                .position(|name| *name == column.name)
                .expect("the key's columns in either order are the same");
            (column.name.as_str(), &key_values[at])
        }))?;
        let row_hlc: Option<String> = row.get(hlc_index).map_err(DatabaseError::from)?;
        let raw_hlcs: Option<String> = row.get(hlc_index + 1).map_err(DatabaseError::from)?;
        let column_hlcs = json_map(raw_hlcs, table, COLUMN_HLCS_COLUMN)?;
        let raw_sigs: Option<String> = row.get(hlc_index + 2).map_err(DatabaseError::from)?;
        // A signature map a migration filled with something else counts as
        // none: every value is then signed again.
        let sigs = json_map(raw_sigs, table, COLUMN_SIGS_COLUMN).unwrap_or_default();
        let mut columns = Vec::new();
        for (offset, column) in data_columns.iter().enumerate() {
            let own = column_hlcs.get(&column.name).and_then(JsonValue::as_str);
            let Some(hlc) = shipped_hlc(own, row_hlc.as_deref(), column_hlcs.is_empty()) else {
                continue;
            };
            let value = convert_value_ref_to_json(row.get_ref(data_start + offset)?)?;
            columns.push((column.name.clone(), hlc.to_string(), value));
        }
        rows.push(RowToSign {
            row_key,
            columns,
            sigs,
        });
        last = Some(key_values);
    }
    Ok((rows, last))
}

/// The JSON object a row stores in `column`; `NULL` is an empty one.
fn json_map(raw: Option<String>, table: &str, column: &str) -> Result<Map<String, JsonValue>> {
    match raw {
        Some(raw) => {
            Ok(
                serde_json::from_str(&raw).map_err(|source| DatabaseError::SerializationError {
                    context: format!("{column} of a row in '{table}'"),
                    source,
                })?,
            )
        }
        None => Ok(Map::new()),
    }
}

/// The key a table's config holds for an unfinished table: the key of the
/// last row signed, as a JSON array.
pub(super) fn parse_cursor(table: &str, value: &str) -> Result<Vec<JsonValue>> {
    serde_json::from_str(value).map_err(|source| {
        DatabaseError::SerializationError {
            context: format!("signature upgrade position of '{table}'"),
            source,
        }
        .into()
    })
}
