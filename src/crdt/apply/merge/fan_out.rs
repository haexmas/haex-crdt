//! The cells of a merge (research R4): the merged row's newer cells move
//! into the survivor ([`absorb`]), and every moved cell keeps its HLC and
//! is signed and queued by this store ([`Moved`]).
//!
//! The merged row is taken out with the triggers off; its delete-log entry
//! is written when the round ends ([`super::Merges::finish`]), or came
//! with the delete that found it here.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Map, Value as JsonValue};

use crate::crdt::apply::delete_propagation::insert_suppressed_by_deletes;
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::row::{
    cell_hlcs, cell_wins, data_columns, fetch_existing_hlcs, fetch_existing_values,
};
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
};
use crate::crdt::hlc::hlc_max;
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
    let crate_owned = [
        HLC_TIMESTAMP_COLUMN,
        COLUMN_HLCS_COLUMN,
        COLUMN_SIGS_COLUMN,
    ];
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

/// A row [`absorb`] took out of its table: its data columns' values and
/// the HLC of each cell, and its device-local values.
struct Taken {
    values: Vec<SqlValue>,
    local: Vec<(String, SqlValue)>,
    row_hlc: String,
    hlcs: Key,
}

impl Taken {
    fn hlc(&self, column: &str) -> Option<String> {
        self.hlcs
            .get(column)
            .and_then(JsonValue::as_str)
            .filter(|hlc| !hlc.is_empty())
            .map(str::to_string)
    }
}

/// Moves row `from` of `table` into row `to`: each of its cells newer than
/// `to`'s goes there with its HLC, and `from` is taken out. Without a row
/// `to`, `from` takes its key, unless a delete of `to` shadows all of
/// `from`'s cells: then `from` just goes. Returns the row HLC `from` had,
/// `None` if there was no row `from`. A row `to` among `created` holds only
/// defaults for its device-local columns and takes `from`'s values.
pub(super) fn absorb(
    tx: &Transaction<'_>,
    table: &str,
    from: &Key,
    to: &Key,
    created: &Created,
    moved: &mut Moved,
) -> Result<Option<String>> {
    if from == to || !is_safe_identifier(table) {
        return Ok(None);
    }
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    validate_key(table, &schema, from)?;
    validate_key(table, &schema, to)?;
    let columns = data_columns(&schema);
    let Some(taken) = take(tx, table, &schema, &columns, from)? else {
        return Ok(None);
    };
    let from_hlc = taken.row_hlc.clone();
    let Some((to_where, to_values)) = build_pk_where_from_map(to) else {
        return Ok(Some(from_hlc));
    };
    let moving = match fetch_existing_hlcs(tx, table, &to_where, &to_values)? {
        Some((row_hlc, map)) => {
            let kept = cell_hlcs(&columns, &row_hlc, map);
            let kept_values = fetch_existing_values(
                tx,
                table,
                &to_where,
                &to_values,
                columns.iter().map(|column| (*column).to_string()),
            )?;
            merge_into(
                tx,
                table,
                &columns,
                &taken,
                (&to_where, &to_values),
                &row_hlc,
                kept,
                kept_values,
                created.contains(&(table.to_string(), canonical(&schema, to)?)),
            )?
        }
        None => insert_as(tx, table, &columns, taken, to)?,
    };
    moved.add(
        table,
        &schema,
        to,
        moving.into_iter().map(|i| columns[i].to_string()),
    )?;
    Ok(Some(from_hlc))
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

/// Reads row `key` of `table` and deletes it, with its resend entries.
fn take(
    tx: &Transaction<'_>,
    table: &str,
    schema: &[ColumnInfo],
    columns: &[&str],
    key: &Key,
) -> Result<Option<Taken>> {
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(None);
    };
    let params = ValueConverter::convert_params(&values)?;
    let local = local_columns(schema);
    let read: Vec<&str> = columns.iter().chain(&local).copied().collect();
    let select: String = read.iter().map(|c| format!("\"{c}\", ")).collect();
    let stored = tx
        .query_row(
            &format!(
                "SELECT {select}COALESCE({HLC_TIMESTAMP_COLUMN}, ''), {COLUMN_HLCS_COLUMN} \
                 FROM \"{table}\" WHERE {where_clause}"
            ),
            rusqlite::params_from_iter(params.iter()),
            |row| {
                let values = (0..read.len())
                    .map(|i| row.get::<_, SqlValue>(i))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((
                    values,
                    row.get::<_, String>(read.len())?,
                    row.get::<_, Option<String>>(read.len() + 1)?,
                ))
            },
        )
        .optional()?;
    let Some((mut values, row_hlc, map)) = stored else {
        return Ok(None);
    };
    let map: Key = map
        .as_deref()
        .and_then(|map| serde_json::from_str(map).ok())
        .unwrap_or_default();
    tx.execute(
        &format!("DELETE FROM \"{table}\" WHERE {where_clause}"),
        rusqlite::params_from_iter(params.iter()),
    )?;
    resend::remove_row(tx, table, &canonical(schema, key)?)?;
    let local = local
        .into_iter()
        .map(str::to_string)
        .zip(values.split_off(columns.len()))
        .collect();
    Ok(Some(Taken {
        local,
        hlcs: cell_hlcs(columns, &row_hlc, map),
        values,
        row_hlc,
    }))
}

/// Writes the cells of `taken` newer than the stored row's (`kept`) into
/// it. Returns the indices of the columns moved.
#[allow(clippy::too_many_arguments)]
fn merge_into(
    tx: &Transaction<'_>,
    table: &str,
    columns: &[&str],
    taken: &Taken,
    (to_where, to_values): (&str, &[JsonValue]),
    to_row_hlc: &str,
    mut kept: Key,
    kept_values: HashMap<String, SqlValue>,
    adopt_local: bool,
) -> Result<Vec<usize>> {
    let moving: Vec<(usize, String)> = columns
        .iter()
        .enumerate()
        .filter_map(|(i, column)| {
            let hlc = taken.hlc(column)?;
            let stored = kept
                .get(*column)
                .and_then(JsonValue::as_str)
                .filter(|stored| !stored.is_empty());
            stored
                .is_none_or(|stored| {
                    cell_wins(
                        &hlc,
                        &taken.values[i],
                        stored,
                        kept_values.get(*column).unwrap_or(&SqlValue::Null),
                    )
                })
                .then_some((i, hlc))
        })
        .collect();
    let local: &[(String, SqlValue)] = if adopt_local { &taken.local } else { &[] };
    if moving.is_empty() && local.is_empty() {
        return Ok(Vec::new());
    }
    for (i, hlc) in &moving {
        kept.insert(columns[*i].to_string(), JsonValue::from(hlc.as_str()));
    }
    let row_hlc = hlc_max(
        moving
            .iter()
            .map(|(_, hlc)| hlc.as_str())
            .chain(Some(to_row_hlc).filter(|hlc| !hlc.is_empty())),
    )
    .unwrap_or_default()
    .to_string();
    let set: String = moving
        .iter()
        .map(|(i, _)| columns[*i])
        .chain(local.iter().map(|(column, _)| column.as_str()))
        .enumerate()
        .map(|(n, column)| format!("\"{column}\" = ?{}, ", n + 3))
        .collect();
    let mut params = vec![
        SqlValue::Text(row_hlc),
        SqlValue::Text(JsonValue::Object(kept).to_string()),
    ];
    params.extend(moving.iter().map(|(i, _)| taken.values[*i].clone()));
    params.extend(local.iter().map(|(_, value)| value.clone()));
    // The bare `?` of the key's `WHERE` number on after the cells.
    params.extend(ValueConverter::convert_params(to_values)?);
    tx.execute(
        &format!(
            "UPDATE \"{table}\" SET {set}{HLC_TIMESTAMP_COLUMN} = ?1, \
             {COLUMN_HLCS_COLUMN} = ?2 WHERE {to_where}"
        ),
        rusqlite::params_from_iter(params.iter()),
    )?;
    Ok(moving.into_iter().map(|(i, _)| i).collect())
}

/// Inserts `taken` under key `to`, unless a delete of `to` shadows all of
/// its cells. Returns the indices of the columns moved.
fn insert_as(
    tx: &Transaction<'_>,
    table: &str,
    columns: &[&str],
    taken: Taken,
    to: &Key,
) -> Result<Vec<usize>> {
    let moving: Vec<(usize, String)> = columns
        .iter()
        .enumerate()
        .filter_map(|(i, column)| Some((i, taken.hlc(column)?)))
        .collect();
    let newest = hlc_max(moving.iter().map(|(_, hlc)| hlc.as_str())).unwrap_or_default();
    if shadowed(tx, table, to, newest)? {
        return Ok(Vec::new());
    }
    let all: Vec<&str> = to
        .keys()
        .map(String::as_str)
        .chain(columns.iter().copied())
        .chain(taken.local.iter().map(|(column, _)| column.as_str()))
        .collect();
    let placeholders = (1..=all.len() + 2)
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut params: Vec<SqlValue> =
        ValueConverter::convert_params(&to.values().cloned().collect::<Vec<_>>())?;
    params.extend(taken.values);
    params.extend(taken.local.iter().map(|(_, value)| value.clone()));
    params.push(SqlValue::Text(taken.row_hlc));
    params.push(SqlValue::Text(JsonValue::Object(taken.hlcs).to_string()));
    tx.execute(
        &format!(
            "INSERT INTO \"{table}\" ({}, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}) \
             VALUES ({placeholders})",
            quoted(&all)
        ),
        rusqlite::params_from_iter(params.iter()),
    )?;
    Ok(moving.into_iter().map(|(i, _)| i).collect())
}

/// Whether a delete of row `key` of `table` shadows a row whose newest
/// cell is at `newest`.
fn shadowed(tx: &Transaction<'_>, table: &str, key: &Key, newest: &str) -> Result<bool> {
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
