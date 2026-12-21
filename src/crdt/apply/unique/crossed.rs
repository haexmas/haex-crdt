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
        signer: &dyn SignatureProvider,
        plan: &PlannedWrite<'_>,
        stamp: &LocalStamp,
    ) -> Result<StoredLoss> {
        let key = self.holder.row_key;
        let (where_clause, pk_values) =
            build_pk_where_from_map(&parse_key(&key)?).ok_or_else(|| unusable(&key))?;
        let row = LocalRow {
            table_name: plan.table_name,
            row_key: &key,
            where_clause: &where_clause,
            pk_values: &pk_values,
            row_hlc: &self.holder.row_hlc,
            has_sigs_column: plan.has_sigs_column,
        };
        let mut cells = Vec::new();
        let mut clears = Vec::new();
        for column in self.index.nullable {
            cells.push(stored_cell(
                tx,
                plan.table_name,
                &where_clause,
                &pk_values,
                &column,
            )?);
            clears.push((column, Value::Null));
        }
        write_local_cells(tx, signer, &row, &clears, stamp)?;
        Ok(StoredLoss {
            loser: key,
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
    loser: String,
    claim: DisplacedClaim,
}

impl StoredLoss {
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
