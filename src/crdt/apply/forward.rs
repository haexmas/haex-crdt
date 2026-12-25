//! Passing resent values on (spec 014).
//!
//! A resend carries a value that a store pulling from this one may be past
//! already: the scan offers the value under its old clock only. What a
//! resend changed here therefore ships once more as a delivery of this
//! store. A value that changed nothing is not passed on, which ends the
//! exchange: every landing raises a cell in the order all stores share.

use std::collections::{HashMap, HashSet};

use rusqlite::Transaction;
use serde_json::{Map, Value as JsonValue};
use uhlc::Timestamp;

use crate::crdt::apply::canonicalize_json;
use crate::crdt::apply::report::ApplyOutcome;
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::hold::classify::Candidate;
use crate::crdt::hold::separate::{cell_identity, CellIdentity};
use crate::crdt::resend;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::get_table_schema;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// Queues every resent cell of `ready` that landed, by the resend itself or
/// by the same write shipped beside it under its own HLC. What arrived as one
/// delivery leaves as one, under one new stamp. A cell this call queued
/// itself (a clear, a merge) keeps that delivery, which other cells share;
/// `before` is the store's clock from before the call wrote anything.
pub(super) fn forward_resends(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    ready: &[Candidate],
    outcome: &ApplyOutcome,
    before: Option<&Timestamp>,
) -> Result<()> {
    let resends = |candidate: &Candidate| {
        let mut changes = candidate.changes.iter();
        changes.any(|change| change.delivered_at.is_some())
    };
    if !ready.iter().any(resends) {
        return Ok(());
    }
    let before = before.map(ToString::to_string).unwrap_or_default();
    let skipped: HashSet<usize> = outcome.skipped.iter().map(|s| s.input_index).collect();
    let landed: HashSet<CellIdentity> = ready
        .iter()
        .flat_map(Candidate::indexed)
        .filter(|(index, _)| !skipped.contains(index))
        .map(|(_, change)| cell_identity(change))
        .collect();
    let mut key_columns = HashMap::new();
    for candidate in ready {
        let mut delivery: Option<String> = None;
        for change in &candidate.changes {
            if change.delivered_at.is_none() || !landed.contains(&cell_identity(change)) {
                continue;
            }
            let Some(row_key) = stored_row_key(tx, change, &mut key_columns)? else {
                continue;
            };
            let queued =
                resend::delivery_of(tx, &change.table_name, &row_key, &change.column_name)?;
            if queued.is_some_and(|queued| hlc_is_newer(&queued, &before)) {
                continue;
            }
            if delivery.is_none() {
                let stamp = hlc_service
                    .new_timestamp_and_persist(tx)
                    .map_err(DatabaseError::from)?;
                delivery = Some(stamp.to_string());
            }
            resend::queue_local_write(
                tx,
                &change.table_name,
                &row_key,
                &change.column_name,
                delivery.as_deref().unwrap_or_default(),
            )?;
        }
    }
    Ok(())
}

/// The row key of `change` as this store spells it: the key columns in the
/// order of its table. The triggers and the scan find an entry by that text.
/// `key_columns` keeps them by table.
fn stored_row_key<'a>(
    tx: &Transaction<'_>,
    change: &'a ColumnChange,
    key_columns: &mut HashMap<&'a str, Vec<String>>,
) -> Result<Option<String>> {
    let table = change.table_name.as_str();
    if !key_columns.contains_key(table) {
        let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
        let keys = schema.into_iter().filter(|column| column.is_pk);
        key_columns.insert(table, keys.map(|column| column.name).collect());
    }
    let Ok(sent) = serde_json::from_str::<Map<String, JsonValue>>(&change.row_pks) else {
        return Ok(None);
    };
    let parts: Option<Vec<(&str, JsonValue)>> = key_columns[table]
        .iter()
        .map(|name| Some((name.as_str(), canonicalize_json(sent.get(name)?))))
        .collect();
    let Some(parts) = parts else {
        return Ok(None);
    };
    Ok(Some(row_key_json(parts.iter().map(|(n, v)| (*n, v)))?))
}
