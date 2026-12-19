//! The rows that refer to a merged row follow it to the survivor (spec
//! 011, FR-005): a referring value outside the row's key is rewritten in
//! place, one in the key moves the row to the key that names the survivor,
//! merging cell by cell with a row already there ([`super::fan_out::absorb`]).
//! Every rewritten cell keeps its HLC.
//!
//! Only a foreign key that names its parent's key is followed. One that
//! names the merge index's own columns needs nothing: both rows hold equal
//! values there.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value as JsonValue;

use super::fan_out::{absorb, quoted, Key, Moved};
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;

/// A foreign key of a synced table that names its parent's key: `from[i]`
/// refers to the parent's `to[i]`.
#[derive(Clone)]
pub(super) struct ForeignKey {
    pub child: String,
    pub parent: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

impl ForeignKey {
    /// The parent key the values of `row` refer to.
    pub(super) fn parent_key(&self, row: &Key) -> Key {
        self.from
            .iter()
            .zip(&self.to)
            .filter_map(|(from, to)| Some((to.clone(), row.get(from)?.clone())))
            .collect()
    }

    /// Sets `row`'s referring values to those of `parent`.
    pub(super) fn point_at(&self, row: &mut Key, parent: &Key) {
        for (from, to) in self.from.iter().zip(&self.to) {
            if let Some(value) = parent.get(to) {
                row.insert(from.clone(), value.clone());
            }
        }
    }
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
            let key: Vec<String> = primary_key(tx, &parent)?;
            let to: Vec<String> = if to.iter().all(Option::is_none) {
                key.clone()
            } else {
                to.into_iter().flatten().collect()
            };
            let (mut named, mut sorted_key) = (to.clone(), key);
            named.sort();
            sorted_key.sort();
            if !sorted_key.is_empty() && from.len() == to.len() && named == sorted_key {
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

fn primary_key(tx: &Transaction<'_>, table: &str) -> Result<Vec<String>> {
    let mut stmt =
        tx.prepare_cached("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?;
    let names = stmt
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Points every row that refers to row `merged` of `parent` at
/// `survivor` instead.
pub(super) fn rewrite_references(
    tx: &Transaction<'_>,
    foreign_keys: &[ForeignKey],
    parent: &str,
    merged: &Key,
    survivor: &Key,
    moved: &mut Moved,
) -> Result<()> {
    for fk in foreign_keys.iter().filter(|fk| fk.parent == parent) {
        let values: Vec<JsonValue> = fk
            .to
            .iter()
            .filter_map(|c| merged.get(c).cloned())
            .collect();
        if values.len() != fk.to.len() || !is_safe_identifier(&fk.child) {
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
            point_row_at(tx, fk, &key, survivor, moved)?;
        }
    }
    Ok(())
}

/// The parent key row `key` of `fk.child` refers to through `fk`; `None`
/// when the row is gone or a value is `NULL`.
pub(super) fn referenced(tx: &Transaction<'_>, fk: &ForeignKey, key: &Key) -> Result<Option<Key>> {
    let missing: Vec<&str> = fk
        .from
        .iter()
        .filter(|c| !key.contains_key(*c))
        .map(String::as_str)
        .collect();
    let mut row = key.clone();
    if !missing.is_empty() {
        let Some((where_clause, values)) = build_pk_where_from_map(key) else {
            return Ok(None);
        };
        let params = ValueConverter::convert_params(&values)?;
        let found = tx
            .query_row(
                &format!(
                    "SELECT {} FROM \"{}\" WHERE {where_clause}",
                    quoted(&missing),
                    fk.child
                ),
                rusqlite::params_from_iter(params.iter()),
                |r| {
                    (0..missing.len())
                        .map(|i| Ok(ValueConverter::rusqlite_value_to_json(&r.get(i)?)))
                        .collect::<rusqlite::Result<Vec<_>>>()
                },
            )
            .optional()?;
        let Some(found) = found else {
            return Ok(None);
        };
        row.extend(missing.iter().map(|c| c.to_string()).zip(found));
    }
    let parent = fk.parent_key(&row);
    Ok((parent.len() == fk.to.len() && parent.values().all(|v| !v.is_null())).then_some(parent))
}

/// Points row `key` of `fk.child` at `parent` through `fk`, keeping every
/// cell's HLC: a referring value in the key moves the row, one outside it
/// is rewritten in place.
pub(super) fn point_row_at(
    tx: &Transaction<'_>,
    fk: &ForeignKey,
    key: &Key,
    parent: &Key,
    moved: &mut Moved,
) -> Result<()> {
    let schema = get_table_schema(tx, &fk.child).map_err(DatabaseError::from)?;
    let mut target = key.clone();
    let mut in_place: Vec<(String, JsonValue)> = Vec::new();
    for (from, to) in fk.from.iter().zip(&fk.to) {
        let Some(value) = parent.get(to) else {
            continue;
        };
        if key.contains_key(from) {
            target.insert(from.clone(), value.clone());
        } else {
            in_place.push((from.clone(), value.clone()));
        }
    }
    if target != *key {
        absorb(tx, &fk.child, key, &target, moved)?;
    }
    if in_place.is_empty() {
        return Ok(());
    }
    let Some((where_clause, key_values)) = build_pk_where_from_map(&target) else {
        return Ok(());
    };
    let set = in_place
        .iter()
        .enumerate()
        .map(|(i, (c, _))| format!("\"{c}\" = ?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let mut values: Vec<JsonValue> = in_place.iter().map(|(_, v)| v.clone()).collect();
    values.extend(key_values);
    let params = ValueConverter::convert_params(&values)?;
    let changed = tx.execute(
        &format!("UPDATE \"{}\" SET {set} WHERE {}", fk.child, where_clause),
        rusqlite::params_from_iter(params.iter()),
    )?;
    if changed == 1 {
        moved.add(
            &fk.child,
            &schema,
            &target,
            in_place.into_iter().map(|(c, _)| c),
        )?;
    }
    Ok(())
}
