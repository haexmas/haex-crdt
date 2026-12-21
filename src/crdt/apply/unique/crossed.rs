//! One ordinary UNIQUE loss on each side of a collision. Free the
//! holder's value first, then write the incoming row. Both clears and
//! both recoverable conflicts share the same local transaction.

use rusqlite::types::Value;
use rusqlite::Transaction;

use super::{stored_cell, Holder, PlannedWrite, UniqueIndex};
use crate::crdt::apply::conflict::{self, DisplacedClaim};
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::merge::{parse_key, unusable};
use crate::crdt::apply::report::ApplyOutcome;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// The half of the pair that needs to clear the stored row.
pub(in crate::crdt::apply) struct Pair {
    index: UniqueIndex,
    holder: Holder,
}

impl Pair {
    pub(super) fn new(index: UniqueIndex, holder: Holder) -> Self {
        Self { index, holder }
    }

    pub(in crate::crdt::apply) fn clear(
        self,
        tx: &Transaction<'_>,
        plan: &PlannedWrite<'_>,
    ) -> Result<StoredLoss> {
        let key = self.holder.row_key;
        let (where_clause, pk_values) =
            build_pk_where_from_map(&parse_key(&key)?).ok_or_else(|| unusable(&key))?;
        let mut cells = Vec::new();
        let mut clears = Vec::new();
        for column in &self.index.nullable {
            cells.push(stored_cell(
                tx,
                plan.table_name,
                &where_clause,
                &pk_values,
                column,
            )?);
            clears.push((column.clone(), Value::Null));
        }
        let assignments = clears
            .iter()
            .map(|(column, _)| format!("\"{}\" = NULL", column.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        let params = crate::db::core::ValueConverter::convert_params(&pk_values)?;
        let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|value| value as _).collect();
        tx.execute(
            &format!(
                "UPDATE \"{}\" SET {assignments} WHERE {where_clause}",
                plan.table_name
            ),
            refs.as_slice(),
        )?;
        Ok(StoredLoss {
            table_name: plan.table_name.to_string(),
            loser: key,
            row_hlc: self.holder.row_hlc,
            columns: self.index.nullable,
            where_clause,
            pk_values,
            has_sigs_column: plan.has_sigs_column,
            claim: DisplacedClaim {
                index_name: self.index.name,
                claim_hlc: self.holder.claim_hlc.expect("ordered holder"),
                winner_pks: String::new(),
                cells,
            },
        })
    }
}

/// The winning key is known in its stored form only after the insert.
pub(in crate::crdt::apply) struct StoredLoss {
    table_name: String,
    loser: String,
    row_hlc: String,
    columns: Vec<String>,
    where_clause: String,
    pk_values: Vec<serde_json::Value>,
    has_sigs_column: bool,
    claim: DisplacedClaim,
}

impl StoredLoss {
    pub(in crate::crdt::apply) fn stamp(
        &self,
        tx: &Transaction<'_>,
        signer: &dyn SignatureProvider,
        stamp: &LocalStamp,
    ) -> Result<()> {
        let row = LocalRow {
            table_name: &self.table_name,
            row_key: &self.loser,
            where_clause: &self.where_clause,
            pk_values: &self.pk_values,
            row_hlc: &self.row_hlc,
            has_sigs_column: self.has_sigs_column,
        };
        let cells: Vec<_> = self
            .columns
            .iter()
            .cloned()
            .map(|column| (column, Value::Null))
            .collect();
        write_local_cells(tx, signer, &row, &cells, stamp)
    }

    pub(in crate::crdt::apply) fn record(
        mut self,
        tx: &Transaction<'_>,
        signer: &dyn SignatureProvider,
        table: &str,
        winner: &str,
        stamp: &LocalStamp,
        outcome: &mut ApplyOutcome,
    ) -> Result<()> {
        self.claim.winner_pks = winner.to_string();
        outcome.report.unique_cleared += self.claim.cells.len();
        conflict::record_conflicts(
            tx,
            signer,
            table,
            &self.loser,
            stamp,
            vec![self.claim],
            &mut outcome.conflicts,
        )
    }
}
