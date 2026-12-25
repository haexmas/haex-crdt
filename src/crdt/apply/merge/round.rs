//! The merges of one apply round (research R4): which rows merged, the
//! cells they moved, and the writes the round still owes them when it
//! ends. Every write of the round's merges shares one [`LocalStamp`], so
//! they travel as one group.

use std::collections::{HashMap, HashSet, VecDeque};

use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use super::fan_out::{self, canonical, row_exists, Created, Key, Moved};
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::columns::{DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN, MERGED_INTO_COLUMN};
use crate::crdt::hlc::hlc_is_newer;
use crate::crdt::hlc_order;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

pub(crate) use refused::{without_skipped, SkippedRows};
use refused::{Origin, Refusal};

/// One row merged into another.
struct Merge {
    table: String,
    merged: Key,
    survivor: Key,
    /// Whether this store writes the merged row's delete; a delete that
    /// found the row here is already in the log.
    log: bool,
    origin: Origin,
}

enum Survivor {
    Present(Key),
    Deleted,
    Missing,
    /// `merged_into` names no whole key of the table: a malformed entry.
    Unusable,
}

pub(crate) enum MergeOnDeleteOutcome {
    Merged,
    Pending,
    NotMerged,
}

/// The merges of one round, and the work they leave for its end.
#[derive(Default)]
pub(crate) struct Merges {
    merges: VecDeque<Merge>,
    /// Cells moved to a survivor, to sign and queue at the end.
    moved: Moved,
    /// Cells rewritten as this store's write, to stamp at the end. Until
    /// then they keep the clocks a collision is judged by.
    rewritten: Moved,
    /// Claims cleared by the merges' writes.
    cleared: Vec<land::ClearedClaim>,
    /// Whether the policy signs `UNIQUE` clears.
    may_clear: bool,
    /// Rows merged because a merge's write collided, beyond those the
    /// incoming writes met.
    collisions: usize,
    origin: Origin,
    refused: Option<Refusal>,
    /// Previous keys on both sides, indexed by the losing primary key.
    /// Even the survivor can lose its old alternate key to a newer cell.
    reference_values: HashMap<(String, String), Vec<Key>>,
    /// Rows this round's writes inserted, by table and canonical key: they
    /// hold no device-local values of their own yet.
    created: Created,
    /// Where each row whose key a rewrite moved went, by table and old
    /// canonical key: one row can move once per referring column.
    moves: HashMap<(String, String), Key>,
    /// The newest HLC a merged row or an incoming write carried: the
    /// round's writes are stamped after it, so its delete wins.
    newest: Option<String>,
}

impl Merges {
    /// Folds `hlc` into the newest HLC the round's writes must follow.
    pub(super) fn note(&mut self, hlc: &str) {
        let newer = self
            .newest
            .as_deref()
            .is_none_or(|newest| hlc_is_newer(hlc, newest));
        if !hlc.is_empty() && newer {
            self.newest = Some(hlc.to_string());
        }
    }

    pub(crate) fn new(may_clear: bool) -> Self {
        Self {
            may_clear,
            ..Self::default()
        }
    }

    /// Keeps the values rows `keys` hold before the row named `merged`
    /// moves, to find what referred to it.
    fn remember(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        merged: String,
        keys: &[&Key],
    ) -> Result<()> {
        let snapshots = self
            .reference_values
            .entry((table.to_string(), merged))
            .or_default();
        for key in keys {
            if let Some(values) = fan_out::row_values(tx, table, key)? {
                snapshots.push(values);
            }
        }
        Ok(())
    }

    /// Adds the accepted incoming cells to a source snapshot. The row may
    /// not exist locally yet when its incoming write exposed the collision.
    pub(super) fn remember_incoming_values(
        &mut self,
        table: &str,
        merged: &Key,
        incoming: &Key,
        schema: &[crate::crdt::trigger::ColumnInfo],
        staged: &[crate::crdt::apply::row::StagedColumn<'_>],
    ) -> Result<()> {
        let snapshots = self
            .reference_values
            .entry((table.to_string(), canonical(schema, merged)?))
            .or_default();
        // Keep the original snapshot too. Either spelling of an alternate
        // key may already have children in this batch.
        let mut values = snapshots
            .iter()
            .find(|row| {
                incoming
                    .iter()
                    .all(|(column, value)| row.get(column) == Some(value))
            })
            .unwrap_or(incoming)
            .clone();
        for column in staged {
            values.insert(
                column.change.column_name.clone(),
                ValueConverter::rusqlite_value_to_json(&column.value),
            );
        }
        snapshots.push(values);
        Ok(())
    }

    /// Notes that row `merged` of `table` merged into `survivor`.
    pub(super) fn merged(&mut self, table: &str, merged: Key, survivor: Key, log: bool) {
        self.merges.push_back(Merge {
            table: table.to_string(),
            merged,
            survivor,
            log,
            origin: self.origin.clone(),
        });
    }

    /// Notes a row this round wrote: one written into a survivor in place
    /// of the merged row it named has its cells signed again at the end.
    pub(crate) fn written(&mut self, plan: &PlannedWrite<'_>) -> Result<()> {
        if !plan.exists && !fan_out::local_columns(&plan.schema).is_empty() {
            let row_key = canonical(&plan.schema, &plan.row_pks)?;
            self.created.insert((plan.table_name.to_string(), row_key));
        }
        if plan.into_survivor {
            let columns = plan.staged.iter().map(|s| s.change.column_name.clone());
            self.moved
                .add(plan.table_name, &plan.schema, &plan.row_pks, columns)?;
        }
        Ok(())
    }

    /// Before a winning delete of row `key` of `table` whose entry names
    /// `survivor` (`merged_into`): merges the row into the survivor, the
    /// last one if that merged on in turn. Returns whether it did, the row
    /// being gone then; `false` if no survivor is here.
    pub(crate) fn merge_on_delete(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        key: &Key,
        survivor: &str,
    ) -> Result<MergeOnDeleteOutcome> {
        let survivor = match last_survivor(tx, table, survivor)? {
            Survivor::Present(survivor) => survivor,
            // A later ordinary delete already removed the survivor. The
            // merged row must stay deleted too; there is no row to absorb.
            Survivor::Deleted | Survivor::Unusable => return Ok(MergeOnDeleteOutcome::NotMerged),
            // The delete group can be delivered before the survivor's cells.
            // Keep the ordinary delete behavior here; the survivor's shipped
            // cells carry the merged state in the companion group.
            Survivor::Missing => return Ok(MergeOnDeleteOutcome::Pending),
        };
        if &survivor == key {
            return Ok(MergeOnDeleteOutcome::NotMerged);
        }
        let Some(survivor) = self.absorb(tx, table, key, &survivor, &[])? else {
            return Ok(MergeOnDeleteOutcome::NotMerged);
        };
        self.merged(table, key.clone(), survivor, false);
        Ok(MergeOnDeleteOutcome::Merged)
    }
}

/// The row `survivor` names, or the survivor it merged into in turn if it
/// is gone; `None` if none of them is here.
fn last_survivor(tx: &Transaction<'_>, table: &str, survivor: &str) -> Result<Survivor> {
    let mut current = survivor.to_string();
    let mut visited = HashSet::new();
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    loop {
        if !visited.insert(current.clone()) {
            return Err(DatabaseError::ValidationError {
                reason: format!("cycle in merge deletes for {table} at {current}"),
            }
            .into());
        }
        let Ok(key) = serde_json::from_str::<Key>(&current) else {
            return Ok(Survivor::Missing);
        };
        // A partial key would match any row sharing the columns it names.
        let values: Vec<JsonValue> = key.values().cloned().collect();
        if fan_out::validate_key(table, &schema, &key).is_err()
            || ValueConverter::convert_params(&values).is_err()
        {
            return Ok(Survivor::Unusable);
        }
        if row_exists(tx, table, &key)? {
            return Ok(Survivor::Present(key));
        }
        let latest: Option<Option<String>> = tx
            .query_row(
                &format!(
                    "SELECT {MERGED_INTO_COLUMN} FROM {DELETED_ROWS_TABLE} \
                     WHERE table_name = ?1 AND row_pks = ?2 AND {HLC_TIMESTAMP_COLUMN} IS NOT NULL \
                     ORDER BY {} LIMIT 1",
                    hlc_order::sql_order_desc(HLC_TIMESTAMP_COLUMN)
                ),
                (table, &current),
                |row| row.get(0),
            )
            .optional()?;
        let Some(latest) = latest else {
            return Ok(Survivor::Missing);
        };
        let Some(next) = latest else {
            return Ok(Survivor::Deleted);
        };
        current = next;
    }
}

/// Writes the delete of `merge`'s merged row into the delete log, naming
/// its survivor, as this store's write under the round's stamp.
fn log_delete(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    stamp: &LocalStamp,
    merge: &Merge,
) -> Result<()> {
    if !is_safe_identifier(&merge.table) {
        return Ok(());
    }
    let schema = get_table_schema(tx, &merge.table).map_err(DatabaseError::from)?;
    let row_pks = canonical(&schema, &merge.merged)?;
    let merged_into = canonical(&schema, &merge.survivor)?;
    let id = Uuid::new_v4().to_string();
    tx.execute(
        &format!(
            "INSERT INTO {DELETED_ROWS_TABLE} (id, table_name, row_pks, {MERGED_INTO_COLUMN}) \
             VALUES (?1, ?2, ?3, ?4)"
        ),
        (&id, &merge.table, &row_pks, &merged_into),
    )?;
    let pk_values = [JsonValue::from(id.as_str())];
    let row_key = row_key_json([("id", &pk_values[0])])?;
    let row = LocalRow {
        table_name: DELETED_ROWS_TABLE,
        row_key: &row_key,
        where_clause: "\"id\" = ?",
        pk_values: &pk_values,
        row_hlc: "",
        has_sigs_column: true,
    };
    let cells = [
        (
            "table_name".to_string(),
            SqlValue::Text(merge.table.clone()),
        ),
        ("row_pks".to_string(), SqlValue::Text(row_pks)),
        (MERGED_INTO_COLUMN.to_string(), SqlValue::Text(merged_into)),
    ];
    write_local_cells(tx, signer, &row, &cells, stamp)
}

mod finish;
mod land;
mod refused;
#[cfg(test)]
mod tests;
