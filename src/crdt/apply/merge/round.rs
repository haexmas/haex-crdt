//! The merges of one apply round (research R4): which rows merged, the
//! cells they moved, and the writes the round still owes them when it
//! ends. Every write of the round's merges shares one [`LocalStamp`], so
//! they travel as one group.

use std::collections::VecDeque;

use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use super::fan_out::{self, canonical, row_exists, Key, Moved};
use super::references::{self, Writer};
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::columns::{DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN, MERGED_INTO_COLUMN};
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// How many merges a delete may follow to find its survivor; survivors
/// only ever have smaller keys, so a real chain never comes near.
const MAX_CHAIN: usize = 64;

/// One row merged into another.
struct Merge {
    table: String,
    merged: Key,
    survivor: Key,
    /// Whether this store writes the merged row's delete; a delete that
    /// found the row here is already in the log.
    log: bool,
}

enum Survivor {
    Present(Key),
    Deleted,
    Missing,
}

/// The merges of one round, and the work they leave for its end.
#[derive(Default)]
pub(crate) struct Merges {
    merges: Vec<Merge>,
    /// Cells moved to a survivor, to sign and queue at the end.
    moved: Moved,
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

    /// Moves the stored row `merged` of `table` into `survivor` now; see
    /// [`fan_out::absorb`].
    pub(super) fn absorb(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        merged: &Key,
        survivor: &Key,
    ) -> Result<bool> {
        let taken = fan_out::absorb(tx, table, merged, survivor, &mut self.moved)?;
        if let Some(hlc) = &taken {
            self.note(hlc);
        }
        Ok(taken.is_some())
    }

    /// Notes that row `merged` of `table` merged into `survivor`.
    pub(super) fn merged(&mut self, table: &str, merged: Key, survivor: Key, log: bool) {
        self.merges.push(Merge {
            table: table.to_string(),
            merged,
            survivor,
            log,
        });
    }

    /// Notes a row this round wrote: one written into a survivor in place
    /// of the merged row it named has its cells signed again at the end.
    pub(crate) fn written(&mut self, plan: &PlannedWrite<'_>) -> Result<()> {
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
    ) -> Result<bool> {
        let survivor = match last_survivor(tx, table, survivor)? {
            Survivor::Present(survivor) => survivor,
            // A later ordinary delete already removed the survivor. The
            // merged row must stay deleted too; there is no row to absorb.
            Survivor::Deleted => return Ok(false),
            // No survivor and no tombstone means this delete arrived ahead
            // of its required merge group. Abort so it can be retried.
            Survivor::Missing => {
                return Err(DatabaseError::ValidationError {
                    reason: format!("merge survivor for {table} is not available yet"),
                }
                .into())
            }
        };
        if &survivor == key || !self.absorb(tx, table, key, &survivor)? {
            return Ok(false);
        }
        self.merged(table, key.clone(), survivor, false);
        Ok(true)
    }

    /// The end of a round, after its writes and deletes: points the rows
    /// referring to each merged row at its survivor, writes the merged
    /// rows' deletes with their survivors queued to ship along, and signs
    /// and queues every moved cell, all under one stamp of this store's
    /// clock after `newest_seen`.
    pub(crate) fn finish(
        mut self,
        tx: &Transaction<'_>,
        hlc_service: &HlcService,
        signer: Option<&dyn SignatureProvider>,
        newest_seen: Option<&str>,
    ) -> Result<()> {
        if self.merges.is_empty() && self.moved.is_empty() {
            return Ok(());
        }
        let Some(signer) = signer else {
            // Nothing merges without a signer.
            return Ok(());
        };
        if let Some(hlc) = newest_seen {
            self.note(hlc);
        }
        let newest = self.newest.take().unwrap_or_default();
        // An ordinary delete of this store, newer than every merged cell.
        let stamp = LocalStamp::now_after(tx, hlc_service, &newest)?;
        let writer = Writer {
            signer,
            stamp: &stamp,
        };
        let foreign_keys = references::foreign_keys(tx)?;
        let mut queue: VecDeque<Merge> = std::mem::take(&mut self.merges).into();
        while let Some(merge) = queue.pop_front() {
            let moved_rows = references::rewrite_references(
                tx,
                &writer,
                &foreign_keys,
                &merge.table,
                &merge.merged,
                &merge.survivor,
                &mut self.moved,
            )?;
            queue.extend(
                moved_rows
                    .into_iter()
                    .map(|(table, merged, survivor)| Merge {
                        table,
                        merged,
                        survivor,
                        log: true,
                    }),
            );
            if merge.log {
                log_delete(tx, &writer, &merge)?;
                // The survivor ships whole with the delete, so a store
                // that still holds the merged row finds it there.
                fan_out::queue_row(tx, &merge.table, &merge.survivor, &stamp.delivery)?;
            }
        }
        self.moved.sign_and_queue(tx, signer, &stamp.delivery)
    }
}

/// The row `survivor` names, or the survivor it merged into in turn if it
/// is gone; `None` if none of them is here.
fn last_survivor(tx: &Transaction<'_>, table: &str, survivor: &str) -> Result<Survivor> {
    let mut current = survivor.to_string();
    for _ in 0..MAX_CHAIN {
        let Ok(key) = serde_json::from_str::<Key>(&current) else {
            return Ok(Survivor::Missing);
        };
        if row_exists(tx, table, &key)? {
            return Ok(Survivor::Present(key));
        }
        let latest: Option<Option<String>> = tx
            .query_row(
                &format!(
                    "SELECT {MERGED_INTO_COLUMN} FROM {DELETED_ROWS_TABLE} \
                     WHERE table_name = ?1 AND row_pks = ?2 AND {HLC_TIMESTAMP_COLUMN} IS NOT NULL \
                     ORDER BY {HLC_TIMESTAMP_COLUMN} DESC LIMIT 1"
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
    Ok(Survivor::Missing)
}

/// Writes the delete of `merge`'s merged row into the delete log, naming
/// its survivor, as this store's write under the round's stamp.
fn log_delete(tx: &Transaction<'_>, writer: &Writer<'_>, merge: &Merge) -> Result<()> {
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
    write_local_cells(tx, writer.signer, &row, &cells, writer.stamp)
}
