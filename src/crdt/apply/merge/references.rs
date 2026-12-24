//! The rows that refer to a merged row follow it to the survivor (spec
//! 011, FR-005): a referring value outside the row's key is rewritten in
//! place as a new write of this store, stamped and signed; one in the key
//! moves the row to the key that names the survivor, its cells keeping
//! their HLCs and merging cell by cell with a row already there
//! ([`super::fan_out::absorb`]), and the row at the old key is merged away
//! in turn, so its delete names the row it moved to.
//!
//! Only a foreign key that names its parent's key is followed. One that
//! names the merge index's own columns needs nothing: both rows hold equal
//! values there.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, ToSql, Transaction};
use serde_json::Value as JsonValue;

use super::fan_out::{absorb, canonical, quoted, row_values, Created, Key, Moved};
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::row::fetch_existing_hlcs;
use crate::crdt::columns::COLUMN_SIGS_COLUMN;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::crdt::unique_index::unique_indexes;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::SignatureProvider;

#[cfg(test)]
mod tests;

/// A foreign key of a synced table that names its parent's key: `from[i]`
/// refers to the parent's `to[i]`.
#[derive(Clone)]
pub(super) struct ForeignKey {
    pub child: String,
    pub parent: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

/// The foreign keys of every synced table that name their parent's key.
pub(super) fn foreign_keys(tx: &Transaction<'_>) -> Result<Vec<ForeignKey>> {
    let mut found = Vec::new();
    for child in discover_crdt_tables(tx)? {
        let mut stmt = tx.prepare_cached(
            "SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1) \
             ORDER BY id, seq",
        )?;
        let rows = stmt
            .query_map([&child], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // id → (parent, from columns, to columns)
        type Columns = (String, Vec<String>, Vec<Option<String>>);
        let mut by_id: BTreeMap<i64, Columns> = BTreeMap::new();
        for (id, parent, from, to) in rows {
            let entry = by_id.entry(id).or_insert((parent, Vec::new(), Vec::new()));
            entry.1.push(from);
            entry.2.push(to);
        }
        for (parent, from, to) in by_id.into_values() {
            let parent_keys = unique_parent_keys(tx, &parent)?;
            let to: Vec<String> = if to.iter().all(Option::is_none) {
                parent_keys.first().cloned().unwrap_or_default()
            } else {
                to.into_iter().flatten().collect()
            };
            if from.len() == to.len() && parent_keys.iter().any(|key| same_column_set(key, &to)) {
                found.push(ForeignKey {
                    child: child.clone(),
                    parent,
                    from,
                    to,
                });
            }
        }
    }
    Ok(found)
}

fn same_column_set(left: &[String], right: &[String]) -> bool {
    left.len() == right.len()
        && left.iter().all(|name| {
            right
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        })
}

fn unique_parent_keys(tx: &Transaction<'_>, table: &str) -> Result<Vec<Vec<String>>> {
    let mut stmt =
        tx.prepare_cached("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?;
    let primary_key: Vec<String> = stmt
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut keys = vec![primary_key];
    keys.extend(
        unique_indexes(tx, table)?
            .into_iter()
            .filter(|index| !index.partial && !index.has_expression)
            .map(|index| {
                index
                    .columns
                    .into_iter()
                    .map(|column| column.name)
                    .collect()
            }),
    );
    Ok(keys)
}

/// A row a rewritten reference moved: `(table, old key, new key)`.
pub(super) type MovedRow = (String, Key, Key, Key);

/// What a rewrite is made with: this store's signer and the stamp every
/// write of the round's merges shares.
pub(super) struct Writer<'a> {
    pub signer: &'a dyn SignatureProvider,
    pub stamp: &'a LocalStamp,
    pub created: &'a Created,
}

/// Points every row that refers to row `merged` of `parent` at
/// `survivor` instead. Returns the rows whose key moved.
pub(super) fn rewrite_references(
    tx: &Transaction<'_>,
    writer: &Writer<'_>,
    foreign_keys: &[ForeignKey],
    parent: &str,
    merged_values: &Key,
    survivor_values: &Key,
    moved: &mut Moved,
) -> Result<Vec<MovedRow>> {
    let mut moved_rows = Vec::new();
    for fk in foreign_keys
        .iter()
        .filter(|fk| fk.parent.eq_ignore_ascii_case(parent))
    {
        let values: Vec<JsonValue> = fk
            .to
            .iter()
            .filter_map(|c| key_value(merged_values, c).cloned())
            .collect();
        // The survivor's original primary key (and any unchanged
        // alternate key) already points to the right row.
        if values.len() != fk.to.len()
            || !is_safe_identifier(&fk.child)
            || fk
                .to
                .iter()
                .zip(&values)
                .all(|(c, old)| key_value(survivor_values, c) == Some(old))
            || active_owner(tx, parent, fk, &values, survivor_values)?
        {
            continue;
        }
        let schema = get_table_schema(tx, &fk.child).map_err(DatabaseError::from)?;
        let keys: Vec<&str> = schema
            .iter()
            .filter(|c| c.is_pk)
            .map(|c| c.name.as_str())
            .collect();
        let matches = fk
            .from
            .iter()
            .enumerate()
            .map(|(i, c)| format!("\"{c}\" = ?{}", i + 1))
            .collect::<Vec<_>>()
            .join(" AND ");
        let params = ValueConverter::convert_params(&values)?;
        let referring: Vec<Key> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {} FROM \"{}\" WHERE {matches}",
                quoted(&keys),
                fk.child
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
                (0..keys.len())
                    .map(|i| {
                        Ok((
                            keys[i].to_string(),
                            ValueConverter::rusqlite_value_to_json(&row.get(i)?),
                        ))
                    })
                    .collect::<rusqlite::Result<Key>>()
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for key in referring {
            moved_rows.extend(point_row_at(tx, writer, fk, &key, survivor_values, moved)?);
        }
    }
    Ok(moved_rows)
}

/// Historical values may have been acquired by another live row after the
/// merge was recorded. In that case, children using those values already
/// refer to the new owner and must not be redirected to the old survivor.
fn active_owner(
    tx: &Transaction<'_>,
    parent: &str,
    fk: &ForeignKey,
    values: &[JsonValue],
    survivor: &Key,
) -> Result<bool> {
    let schema = get_table_schema(tx, parent).map_err(DatabaseError::from)?;
    let primary: Vec<_> = schema.iter().filter(|column| column.is_pk).collect();
    let conditions = fk
        .to
        .iter()
        .enumerate()
        .map(|(i, column)| format!("{} = ?{}", quote_identifier(column), i + 1))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "SELECT {} FROM {} WHERE {conditions} LIMIT 1",
        primary
            .iter()
            .map(|column| quote_identifier(&column.name))
            .collect::<Vec<_>>()
            .join(", "),
        quote_identifier(parent),
    );
    let params = ValueConverter::convert_params(values)?;
    let refs: Vec<&dyn ToSql> = params.iter().map(|value| value as &dyn ToSql).collect();
    let owner = tx
        .query_row(&sql, refs.as_slice(), |row| {
            primary
                .iter()
                .enumerate()
                .map(|(i, column)| {
                    Ok((
                        column.name.clone(),
                        ValueConverter::rusqlite_value_to_json(&row.get(i)?),
                    ))
                })
                .collect::<rusqlite::Result<Key>>()
        })
        .optional()?;
    let Some(owner) = owner else {
        return Ok(false);
    };
    Ok(canonical(&schema, &owner)? != canonical(&schema, survivor)?)
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// Points row `key` of `fk.child` at `parent` through `fk`: a referring
/// value in the key moves the row with its cells' HLCs, one outside it is
/// written in place under the round's stamp. Returns the move, if any.
fn point_row_at(
    tx: &Transaction<'_>,
    writer: &Writer<'_>,
    fk: &ForeignKey,
    key: &Key,
    parent_values: &Key,
    moved: &mut Moved,
) -> Result<Option<MovedRow>> {
    let schema = get_table_schema(tx, &fk.child).map_err(DatabaseError::from)?;
    let old_values = row_values(tx, &fk.child, key)?.unwrap_or_else(|| key.clone());
    let mut target = key.clone();
    let mut in_place: Vec<(String, JsonValue)> = Vec::new();
    for (from, to) in fk.from.iter().zip(&fk.to) {
        let Some(value) = key_value(parent_values, to) else {
            continue;
        };
        let Some(column) = schema
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(from))
        else {
            continue;
        };
        if key_value(key, from).is_some() {
            target.insert(column.name.clone(), value.clone());
        } else {
            in_place.push((column.name.clone(), value.clone()));
        }
    }
    // Rewrite the source before absorbing it. Otherwise a newer destination
    // value can win `absorb` and then be overwritten by this FK rewrite while
    // retaining the destination's older HLC.
    if !in_place.is_empty() {
        let Some((where_clause, pk_values)) = build_pk_where_from_map(key) else {
            return Ok(None);
        };
        let Some((row_hlc, _)) = fetch_existing_hlcs(tx, &fk.child, &where_clause, &pk_values)?
        else {
            return Ok(None);
        };
        let values: Vec<JsonValue> = in_place.iter().map(|(_, v)| v.clone()).collect();
        let cells: Vec<_> = in_place
            .iter()
            .map(|(c, _)| c.clone())
            .zip(ValueConverter::convert_params(&values)?)
            .collect();
        let row_key = canonical(&schema, key)?;
        let row = LocalRow {
            table_name: &fk.child,
            row_key: &row_key,
            where_clause: &where_clause,
            pk_values: &pk_values,
            row_hlc: &row_hlc,
            has_sigs_column: schema.iter().any(|c| c.name == COLUMN_SIGS_COLUMN),
        };
        write_local_cells(tx, writer.signer, &row, &cells, writer.stamp)?;
    }
    if target == *key {
        return Ok(None);
    }
    absorb(tx, &fk.child, key, &target, writer.created, moved)?;
    Ok(Some((fk.child.clone(), key.clone(), target, old_values)))
}

fn key_value<'a>(key: &'a Key, column: &str) -> Option<&'a JsonValue> {
    key.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(column))
        .map(|(_, value)| value)
}
