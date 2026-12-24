//! Where a merge's writes land. A merge moves or rewrites cells without
//! stating a new claim, so a `UNIQUE` collision it causes is decided by the
//! claims' clocks as they were before: the same on every store. Rows that
//! collide on a merge index merge too, and on another index the older claim
//! is cleared and recorded as a conflict. What neither covers is left to
//! fail as SQLite reports it (see [`super::refused`]).

use std::cmp::Ordering;

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::Value as JsonValue;

use super::Merges;
use crate::crdt::apply::conflict::{DisplacedCell, DisplacedClaim};
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::merge::cells::{shadowed, Cells};
use crate::crdt::apply::merge::fan_out::{self, canonical, row_exists, Key};
use crate::crdt::apply::merge::parse_key;
use crate::crdt::apply::unique::{holder_of, Holder};
use crate::crdt::hlc::{compare_hlc_strings, hlc_max};
use crate::crdt::resend;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier, ColumnInfo};
use crate::crdt::unique_index::{unique_indexes, UniqueIndex};
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// A claim a merge's write cleared, to stamp and record when the round ends.
pub(super) struct ClearedClaim {
    pub table: String,
    pub loser: Key,
    pub claim: DisplacedClaim,
}

/// One row of a synced table.
#[derive(Clone, Copy)]
struct Row<'a> {
    table: &'a str,
    schema: &'a [ColumnInfo],
    key: &'a Key,
}

impl Merges {
    /// Moves row `from` of `table` into row `to`: each of its cells newer
    /// than `to`'s goes there with its HLC, with `rewrite` in place of the
    /// values it names, and `from` is taken out. Without a row `to`, `from`
    /// takes its key, unless a delete of `to` shadows all of `from`'s cells:
    /// then `from` just goes. Returns the key the cells are under, which
    /// differs from `to` if that key merged on; `None` if there was no row
    /// `from`.
    pub(in crate::crdt::apply::merge) fn absorb(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        from: &Key,
        to: &Key,
        rewrite: &[(String, SqlValue)],
    ) -> Result<Option<Key>> {
        if from == to || !is_safe_identifier(table) {
            return Ok(None);
        }
        let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
        fan_out::validate_key(table, &schema, from)?;
        fan_out::validate_key(table, &schema, to)?;
        let from_name = canonical(&schema, from)?;
        self.remember(tx, table, from_name.clone(), &[from, to])?;
        let Some(mut source) = Cells::read(tx, table, &schema, from)? else {
            return Ok(None);
        };
        delete_row(tx, table, from)?;
        resend::remove_row(tx, table, &from_name)?;
        self.note(&source.row_hlc);
        for (column, value) in rewrite {
            source.values.insert(column.clone(), value.clone());
        }
        // A rewrite of this store is newer than any delete it has seen.
        let pending = self.rewritten.remove(table, &from_name);
        let fresh = rewrite.is_empty() && pending.is_empty();

        let mut to = to.clone();
        loop {
            let stored = Cells::read(tx, table, &schema, &to)?;
            let (mut planned, moving) = match &stored {
                Some(stored) => {
                    let mut planned = stored.clone();
                    let new_row = (table.to_string(), canonical(&schema, &to)?);
                    let moving = planned.overlay(&source, self.created.contains(&new_row));
                    (planned, moving)
                }
                None if fresh && shadowed(tx, table, &to, source.newest())? => break,
                None => (source.clone(), source.stamped()),
            };
            if stored.as_ref() != Some(&planned) {
                let row = Row {
                    table,
                    schema: &schema,
                    key: &to,
                };
                if let Some(holder) = self.free(tx, row, &mut planned)? {
                    to = self.combine(tx, row, &holder, &[])?;
                    continue;
                }
                planned.write(tx, table, &to, stored.as_ref())?;
            }
            let carried = moving.iter().filter(|c| pending.contains(*c)).cloned();
            self.rewritten.add(table, &schema, &to, carried)?;
            self.moved.add(table, &schema, &to, moving)?;
            break;
        }
        self.moves
            .insert((table.to_string(), from_name), to.clone());
        Ok(Some(to))
    }

    /// Sets `cells` of row `key` of `table` as this store's own write,
    /// stamped when the round ends. A row that collides with them on a
    /// merge index merges first.
    pub(in crate::crdt::apply::merge) fn rewrite(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        key: &Key,
        cells: &[(String, SqlValue)],
    ) -> Result<()> {
        let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
        let mut key = key.clone();
        while let Some(stored) = Cells::read(tx, table, &schema, &key)? {
            let mut planned = stored.clone();
            for (column, value) in cells {
                planned.values.insert(column.clone(), value.clone());
            }
            if planned != stored {
                let row = Row {
                    table,
                    schema: &schema,
                    key: &key,
                };
                if let Some(holder) = self.free(tx, row, &mut planned)? {
                    key = self.combine(tx, row, &holder, cells)?;
                    continue;
                }
                planned.write(tx, table, &key, Some(&stored))?;
            }
            let columns = cells.iter().map(|(column, _)| column.clone());
            return self.rewritten.add(table, &schema, &key, columns);
        }
        Ok(())
    }

    /// Merges the row being written with `holder`, the row it collides with
    /// on a merge index, and returns the survivor's key, under which the
    /// write goes on. `rewrite` belongs to the row being written.
    fn combine(
        &mut self,
        tx: &Transaction<'_>,
        row: Row<'_>,
        holder: &Key,
        rewrite: &[(String, SqlValue)],
    ) -> Result<Key> {
        let written = canonical(row.schema, row.key)?;
        let (merged, survivor, rewrite) = if written < canonical(row.schema, holder)? {
            (holder, row.key, &[][..])
        } else {
            (row.key, holder, rewrite)
        };
        self.collisions += 1;
        let survivor = match self.absorb(tx, row.table, merged, survivor, rewrite)? {
            Some(key) => key,
            None => {
                let name = (row.table.to_string(), canonical(row.schema, merged)?);
                self.moves.insert(name, survivor.clone());
                survivor.clone()
            }
        };
        self.merged(row.table, merged.clone(), survivor.clone(), true);
        Ok(survivor)
    }

    /// Clears the older of each pair of claims the `planned` cells of `row`
    /// would cross on an index that is not a merge index. Returns the row
    /// they collide with on a merge index, if any.
    fn free(
        &mut self,
        tx: &Transaction<'_>,
        row: Row<'_>,
        planned: &mut Cells,
    ) -> Result<Option<Key>> {
        let mut indexes = unique_indexes(tx, row.table)?;
        indexes.retain(|index| !index.partial && !index.has_expression);
        // Rows that are one merge before any claim of theirs is judged.
        indexes.sort_by_key(|index| !index.is_merge);
        let Some((where_clause, pk_values)) = build_pk_where_from_map(row.key) else {
            return Ok(None);
        };
        loop {
            let mut cleared = false;
            for index in &indexes {
                let Some(values) = claimed(index, row.key, planned)? else {
                    continue;
                };
                let Some(holder) = holder_of(
                    tx,
                    row.table,
                    row.schema,
                    &where_clause,
                    &pk_values,
                    index,
                    &values,
                )?
                else {
                    continue;
                };
                if index.is_merge {
                    return Ok(Some(parse_key(&holder.row_key)?));
                }
                cleared |= self.clear_older(tx, row, planned, index, &holder)?;
            }
            // A cleared claim can free an index whose claims are equal.
            if !cleared {
                return Ok(None);
            }
        }
    }

    /// Writes the older of the two claims on `index` as `NULL`, the planned
    /// one or `holder`'s. Returns `false` if neither may be: the policy
    /// signs no clear, no column admits `NULL` or the claims do not differ.
    fn clear_older(
        &mut self,
        tx: &Transaction<'_>,
        row: Row<'_>,
        planned: &mut Cells,
        index: &UniqueIndex,
        holder: &Holder,
    ) -> Result<bool> {
        let written = hlc_max(index.columns.iter().filter_map(|c| planned.hlc(&c.name)));
        let (Some(written), Some(held)) = (written, holder.claim_hlc.as_deref()) else {
            return Ok(false);
        };
        let order = compare_hlc_strings(written, held);
        if !self.may_clear || index.nullable.is_empty() || order == Ordering::Equal {
            return Ok(false);
        }
        self.note(written);
        self.note(held);
        let claim_hlc = match order {
            Ordering::Less => written.to_string(),
            _ => held.to_string(),
        };
        let holder_key = parse_key(&holder.row_key)?;
        let (loser, winner, displaced) = if order == Ordering::Less {
            let displaced = null_claim(planned, &index.nullable);
            (row.key, &holder_key, displaced)
        } else {
            let Some(stored) = Cells::read(tx, row.table, row.schema, &holder_key)? else {
                return Ok(false);
            };
            let mut cleared = stored.clone();
            let displaced = null_claim(&mut cleared, &index.nullable);
            cleared.write(tx, row.table, &holder_key, Some(&stored))?;
            (&holder_key, row.key, displaced)
        };
        self.cleared.push(ClearedClaim {
            table: row.table.to_string(),
            loser: loser.clone(),
            claim: DisplacedClaim {
                index_name: index.name.clone(),
                claim_hlc,
                winner_pks: canonical(row.schema, winner)?,
                cells: displaced,
            },
        });
        Ok(true)
    }

    /// The key the row at `key` is stored under after the moves so far.
    pub(super) fn current_key(&self, tx: &Transaction<'_>, table: &str, key: Key) -> Result<Key> {
        let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
        let mut current = key;
        for _ in 0..self.moves.len() {
            if row_exists(tx, table, &current)? {
                break;
            }
            let name = (table.to_string(), canonical(&schema, &current)?);
            let Some(next) = self.moves.get(&name) else {
                break;
            };
            current = next.clone();
        }
        Ok(current)
    }
}

/// Writes `columns` of `cells` as `NULL`, their HLCs kept, and returns what
/// they held.
fn null_claim(cells: &mut Cells, columns: &[String]) -> Vec<DisplacedCell> {
    columns
        .iter()
        .map(|column| DisplacedCell {
            column: column.clone(),
            value: cells
                .values
                .insert(column.clone(), SqlValue::Null)
                .unwrap_or(SqlValue::Null),
            hlc: cells.hlc(column).map(str::to_string),
            // The signature covers the place the claim moved from.
            sig: None,
        })
        .collect()
}

/// The values the `planned` cells of row `key` claim on `index`; `None` if
/// one is `NULL`, which collides with nothing.
fn claimed(index: &UniqueIndex, key: &Key, planned: &Cells) -> Result<Option<Vec<SqlValue>>> {
    let mut values = Vec::with_capacity(index.columns.len());
    for column in &index.columns {
        let value = match planned.values.get(&column.name) {
            Some(value) => value.clone(),
            None => {
                let value = key.get(&column.name).cloned().unwrap_or(JsonValue::Null);
                ValueConverter::convert_params(std::slice::from_ref(&value))?
                    .pop()
                    .unwrap_or(SqlValue::Null)
            }
        };
        if value == SqlValue::Null {
            return Ok(None);
        }
        values.push(value);
    }
    Ok(Some(values))
}

fn delete_row(tx: &Transaction<'_>, table: &str, key: &Key) -> Result<()> {
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(());
    };
    let params = ValueConverter::convert_params(&values)?;
    tx.execute(
        &format!("DELETE FROM \"{table}\" WHERE {where_clause}"),
        rusqlite::params_from_iter(params.iter()),
    )?;
    Ok(())
}
