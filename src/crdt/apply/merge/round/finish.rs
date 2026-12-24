//! The writes a round's merges still owe when it ends, all under one stamp
//! of this store's clock.

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::Value as JsonValue;

use super::{log_delete, Merges};
use crate::crdt::apply::conflict;
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::merge::cells::Cells;
use crate::crdt::apply::merge::fan_out::{self, canonical, Key};
use crate::crdt::apply::merge::references;
use crate::crdt::apply::report::ApplyOutcome;
use crate::crdt::apply::{ApplyPolicy, LocalWriteKind};
use crate::crdt::columns::COLUMN_SIGS_COLUMN;
use crate::crdt::hlc::HlcService;
use crate::crdt::trigger::get_table_schema;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

impl Merges {
    /// The end of a round, after its writes and deletes: points the rows
    /// referring to each merged row at its survivor, writes the merged
    /// rows' deletes with their survivors queued to ship along, and signs
    /// and queues every moved cell, all under one stamp of this store's
    /// clock after `newest_seen`. A write a constraint refuses ends it with
    /// the refusal recorded.
    pub(crate) fn finish(
        &mut self,
        tx: &Transaction<'_>,
        hlc_service: &HlcService,
        policy: &dyn ApplyPolicy,
        newest_seen: Option<&str>,
        outcome: &mut ApplyOutcome,
    ) -> Result<()> {
        if self.merges.is_empty() && self.moved.is_empty() {
            return Ok(());
        }
        let signer = signer(policy, LocalWriteKind::Merge)?;
        let foreign_keys = references::foreign_keys(tx)?;
        let mut logs = Vec::new();
        while let Some(merge) = self.merges.pop_front() {
            self.origin = merge.origin.clone();
            let pointed = self.point_referrers(tx, &foreign_keys, &merge);
            if self.guard(pointed)?.is_none() {
                return Ok(());
            }
            if merge.log {
                logs.push(merge);
            }
        }
        if let Some(hlc) = newest_seen {
            self.note(hlc);
        }
        let newest = self.newest.take().unwrap_or_default();
        // An ordinary delete of this store, newer than every merged cell.
        let stamp = LocalStamp::now_after(tx, hlc_service, &newest)?;
        let written = self.stamp_writes(tx, policy, signer, &stamp, outcome);
        if self.guard(written)?.is_none() {
            return Ok(());
        }
        for mut merge in logs {
            merge.survivor = self.current_key(tx, &merge.table, merge.survivor)?;
            log_delete(tx, signer, &stamp, &merge)?;
            // The survivor ships whole with the delete, so a store that
            // still holds the merged row finds it there.
            fan_out::queue_row(tx, &merge.table, &merge.survivor, &stamp.delivery)?;
        }
        outcome.report.merged += std::mem::take(&mut self.collisions);
        std::mem::take(&mut self.moved).sign_and_queue(tx, signer, &stamp.delivery)
    }

    /// Stamps what the merges rewrote and cleared, and records the clears'
    /// conflicts.
    fn stamp_writes(
        &mut self,
        tx: &Transaction<'_>,
        policy: &dyn ApplyPolicy,
        merge_signer: &dyn SignatureProvider,
        stamp: &LocalStamp,
        outcome: &mut ApplyOutcome,
    ) -> Result<()> {
        for (table, key, columns) in std::mem::take(&mut self.rewritten).into_rows() {
            stamp_row(tx, merge_signer, stamp, &table, &key, columns.iter())?;
        }
        for cleared in std::mem::take(&mut self.cleared) {
            let signer = signer(policy, LocalWriteKind::UniqueClear)?;
            let table = cleared.table.as_str();
            let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
            let loser_pks = canonical(&schema, &cleared.loser)?;
            let key = self.current_key(tx, table, cleared.loser)?;
            // A cell a newer value has replaced since is not the clear's.
            if let Some(stored) = Cells::read(tx, table, &schema, &key)? {
                let columns = cleared.claim.cells.iter().filter(|cell| {
                    stored.values.get(&cell.column) == Some(&SqlValue::Null)
                        && stored.hlc(&cell.column).is_some()
                        && stored.hlc(&cell.column) == cell.hlc.as_deref()
                });
                stamp_row(
                    tx,
                    signer,
                    stamp,
                    table,
                    &key,
                    columns.map(|cell| &cell.column),
                )?;
            }
            outcome.report.unique_cleared += cleared.claim.cells.len();
            conflict::record_conflicts(
                tx,
                signer,
                table,
                &loser_pks,
                stamp,
                vec![cleared.claim],
                &mut outcome.conflicts,
            )?;
        }
        Ok(())
    }

    /// Points what refers to `merge`'s merged row at its survivor.
    fn point_referrers(
        &mut self,
        tx: &Transaction<'_>,
        foreign_keys: &[references::ForeignKey],
        merge: &super::Merge,
    ) -> Result<()> {
        let schema = get_table_schema(tx, &merge.table).map_err(DatabaseError::from)?;
        let snapshots = self
            .reference_values
            .remove(&(merge.table.clone(), canonical(&schema, &merge.merged)?))
            .unwrap_or_default();
        let survivor = self.current_key(tx, &merge.table, merge.survivor.clone())?;
        let survivor_values = fan_out::row_values(tx, &merge.table, &survivor)?.unwrap_or_default();
        for merged_values in snapshots {
            references::rewrite_references(
                tx,
                self,
                foreign_keys,
                &merge.table,
                &merged_values,
                &survivor_values,
            )?;
        }
        Ok(())
    }
}

fn signer(policy: &dyn ApplyPolicy, kind: LocalWriteKind) -> Result<&dyn SignatureProvider> {
    policy.local_signer(kind).ok_or_else(|| {
        DatabaseError::ValidationError {
            reason: "apply policy withdrew its local signer during a merge".into(),
        }
        .into()
    })
}

/// Stamps the stored values of `columns` of row `key` as this store's write,
/// if the row is still there. Device-local columns carry no stamp.
fn stamp_row<'a>(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    stamp: &LocalStamp,
    table: &str,
    key: &Key,
    columns: impl Iterator<Item = &'a String>,
) -> Result<()> {
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let Some(stored) = Cells::read(tx, table, &schema, key)? else {
        return Ok(());
    };
    let cells: Vec<(String, SqlValue)> = columns
        .filter(|column| !column.ends_with("_no_sync"))
        .filter_map(|column| Some((column.clone(), stored.values.get(column)?.clone())))
        .collect();
    let Some((where_clause, pk_values)) = build_pk_where_from_map(key) else {
        return Ok(());
    };
    if cells.is_empty() {
        return Ok(());
    }
    let pk_values: Vec<JsonValue> = pk_values;
    let row_key = canonical(&schema, key)?;
    let row = LocalRow {
        table_name: table,
        row_key: &row_key,
        where_clause: &where_clause,
        pk_values: &pk_values,
        row_hlc: &stored.row_hlc,
        has_sigs_column: schema.iter().any(|c| c.name == COLUMN_SIGS_COLUMN),
    };
    write_local_cells(tx, signer, &row, &cells, stamp)
}
