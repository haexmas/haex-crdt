//! What a merge (research R4) asks of rows and their keys, and the cells it
//! moved or rewrote: each moved cell keeps its HLC and is signed and queued
//! by this store ([`Moved`]).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::row::{
    cell_hlcs, data_columns, fetch_existing_hlcs, fetch_existing_values,
};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::resend;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::sign::commit::sign_stored_columns;
use crate::crdt::sign::pending::PendingColumn;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier, ColumnInfo};
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// A row key as a JSON object, column → value.
pub(super) type Key = Map<String, JsonValue>;

/// Rows the round's writes inserted, by table and canonical row key.
pub(super) type Created = HashSet<(String, String)>;

/// Cells a merge moved or rewrote, by table and canonical row key.
#[derive(Default)]
pub(super) struct Moved(BTreeMap<(String, String), (Key, BTreeSet<String>)>);

impl Moved {
    pub(super) fn add(
        &mut self,
        table: &str,
        schema: &[ColumnInfo],
        key: &Key,
        columns: impl IntoIterator<Item = String>,
    ) -> Result<()> {
        let row_key = canonical(schema, key)?;
        self.0
            .entry((table.to_string(), row_key))
            .or_insert_with(|| (key.clone(), BTreeSet::new()))
            .1
            .extend(columns);
        Ok(())
    }

    /// Takes out what is recorded for the row `row_key` names.
    pub(super) fn remove(&mut self, table: &str, row_key: &str) -> BTreeSet<String> {
        self.0
            .remove(&(table.to_string(), row_key.to_string()))
            .map(|(_, columns)| columns)
            .unwrap_or_default()
    }

    /// Every recorded row with its key and columns.
    pub(super) fn into_rows(self) -> impl Iterator<Item = (String, Key, BTreeSet<String>)> {
        self.0
            .into_iter()
            .map(|((table, _), (key, columns))| (table, key, columns))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Signs every moved cell still stored, under the HLC it keeps, and
    /// queues it to ship under `delivery`.
    pub(super) fn sign_and_queue(
        self,
        tx: &Transaction<'_>,
        signer: &dyn SignatureProvider,
        delivery: &str,
    ) -> Result<()> {
        let mut pending = Vec::new();
        for ((table, row_key), (key, columns)) in self.0 {
            if !row_exists(tx, &table, &key)? {
                continue;
            }
            for column in columns {
                resend::queue_local_write(tx, &table, &row_key, &column, delivery)?;
                pending.push(PendingColumn {
                    table: table.clone(),
                    row_key: row_key.clone(),
                    column,
                });
            }
        }
        sign_stored_columns(tx, signer, pending)
    }
}

/// Queues every cell row `key` of `table` holds to ship under `delivery`,
/// with the HLC and signature it has.
pub(super) fn queue_row(
    tx: &Transaction<'_>,
    table: &str,
    key: &Key,
    delivery: &str,
) -> Result<()> {
    if !is_safe_identifier(table) {
        return Ok(());
    }
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let columns = data_columns(&schema);
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(());
    };
    let Some((row_hlc, map)) = fetch_existing_hlcs(tx, table, &where_clause, &values)? else {
        return Ok(());
    };
    let row_key = canonical(&schema, key)?;
    for column in cell_hlcs(&columns, &row_hlc, map).keys() {
        if columns.contains(&column.as_str()) {
            resend::queue_local_write(tx, table, &row_key, column, delivery)?;
        }
    }
    Ok(())
}

/// The canonical row key of `key` under `schema`'s key order.
pub(super) fn canonical(schema: &[ColumnInfo], key: &Key) -> Result<String> {
    Ok(row_key_json(schema.iter().filter(|c| c.is_pk).filter_map(
        |c| Some((c.name.as_str(), key.get(&c.name)?)),
    ))?)
}

pub(super) fn row_exists(tx: &Transaction<'_>, table: &str, key: &Key) -> Result<bool> {
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(false);
    };
    let params = ValueConverter::convert_params(&values)?;
    Ok(tx
        .query_row(
            &format!("SELECT 1 FROM \"{table}\" WHERE {where_clause}"),
            rusqlite::params_from_iter(params.iter()),
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some())
}

/// Reads a row's key and data columns as JSON values for later FK routing.
pub(super) fn row_values(tx: &Transaction<'_>, table: &str, key: &Key) -> Result<Option<Key>> {
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    validate_key(table, &schema, key)?;
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(None);
    };
    let columns: Vec<String> = schema.iter().map(|column| column.name.clone()).collect();
    let stored = fetch_existing_values(tx, table, &where_clause, &values, columns.clone())?;
    if stored.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        columns
            .into_iter()
            .filter_map(|column| {
                stored
                    .get(&column)
                    .map(|value| (column, ValueConverter::rusqlite_value_to_json(value)))
            })
            .collect(),
    ))
}

/// The device-local columns of `schema`, the crate's own left out. No sync
/// can restore them, so a row keeps them when its key moves.
pub(super) fn local_columns(schema: &[ColumnInfo]) -> Vec<&str> {
    let crate_owned = [HLC_TIMESTAMP_COLUMN, COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN];
    schema
        .iter()
        .filter(|c| !c.is_pk && c.name.ends_with("_no_sync"))
        .map(|c| c.name.as_str())
        .filter(|name| !crate_owned.contains(name))
        .collect()
}

pub(super) fn quoted(columns: &[&str]) -> String {
    columns
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A merge key must name exactly one complete row. In particular, never
/// take the source before rejecting a partial or otherwise malformed
/// destination key: `build_pk_where_from_map` can form a valid SQL clause
/// from a partial map, which would otherwise update multiple rows.
pub(super) fn validate_key(table: &str, schema: &[ColumnInfo], key: &Key) -> Result<()> {
    let expected: BTreeSet<&str> = schema
        .iter()
        .filter(|column| column.is_pk)
        .map(|column| column.name.as_str())
        .collect();
    let provided: BTreeSet<&str> = key.keys().map(String::as_str).collect();
    if expected.is_empty() || expected != provided {
        return Err(DatabaseError::ValidationError {
            reason: format!("invalid merge row key for {table}"),
        }
        .into());
    }
    Ok(())
}
