//! The merge records one apply round works with, loaded once per round as
//! the delete shadow map is (research R4), and what the round does with
//! them: redirect a late change naming a merged row to its survivor, refuse
//! a record that cannot apply yet, and collect what the fan-out runs on.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Map, Value as JsonValue};

use super::fan_out::{self, Moved};
use super::references::{self, ForeignKey};
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::columns::{DELETED_ROWS_TABLE, MERGED_ROWS_TABLE};
use crate::crdt::hlc::HlcService;
use crate::crdt::trigger::is_safe_identifier;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// How many merges a chain may hold before it counts as broken; survivors
/// only ever have smaller keys, so a real chain never comes near.
const MAX_CHAIN: usize = 64;

/// The merge records of one round, and the work they leave for its end.
#[derive(Default)]
pub(crate) struct Merges {
    /// `(table, merged key as a sorted JSON object)` → survivor key.
    survivors: HashMap<(String, String), String>,
    /// Every synced table's foreign keys that name their parent's key,
    /// read when first needed.
    foreign_keys: Option<Vec<ForeignKey>>,
    /// Records new on this store in this round: `(table, merged, survivor)`.
    new: Vec<(String, String, String)>,
    /// Rows this round wrote while older records exist, for the foreign
    /// key values they may hold.
    written: Vec<(String, Map<String, JsonValue>)>,
    /// Cells moved or rewritten, to sign and queue at the end.
    moved: Moved,
    /// The delivery HLC this round's merge writes ship under.
    delivery: Option<String>,
}

impl Merges {
    pub(crate) fn load(tx: &Transaction<'_>) -> Result<Self> {
        let mut merges = Merges::default();
        let mut stmt = tx.prepare_cached(&format!(
            "SELECT table_name, merged_pks, survivor_pks FROM {MERGED_ROWS_TABLE}"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (table, merged, survivor) = row?;
            merges.insert(&table, &merged, &survivor);
        }
        Ok(merges)
    }

    fn insert(&mut self, table: &str, merged: &str, survivor: &str) {
        if let Some(merged) = sorted(merged) {
            self.survivors
                .insert((table.to_string(), merged), survivor.to_string());
        }
    }

    /// Notes a record this store wrote itself, with the delivery HLC of
    /// that write.
    pub(super) fn recorded(
        &mut self,
        table: &str,
        merged: &str,
        survivor: &str,
        delivery: String,
    ) -> Result<()> {
        self.insert(table, merged, survivor);
        self.new
            .push((table.to_string(), merged.to_string(), survivor.to_string()));
        self.delivery = Some(delivery);
        Ok(())
    }

    /// The last survivor of the row `key` of `table`, following the chain;
    /// `None` if the row is not merged.
    fn survivor(
        &self,
        table: &str,
        key: &Map<String, JsonValue>,
    ) -> Option<Map<String, JsonValue>> {
        if self.survivors.is_empty() {
            return None;
        }
        let mut current = serde_json::to_string(key).ok()?;
        let mut found = None;
        for _ in 0..MAX_CHAIN {
            let Some(next) = self.survivors.get(&(table.to_string(), current.clone())) else {
                break;
            };
            let next: Map<String, JsonValue> = serde_json::from_str(next).ok()?;
            current = serde_json::to_string(&next).ok()?;
            found = Some(next);
        }
        found
    }

    fn foreign_keys(&mut self, tx: &Transaction<'_>) -> Result<&[ForeignKey]> {
        if self.foreign_keys.is_none() {
            self.foreign_keys = Some(references::foreign_keys(tx)?);
        }
        Ok(self.foreign_keys.as_deref().unwrap_or_default())
    }

    /// `row_pks` of a row of `table` with every merged row it names replaced
    /// by its survivor: the row itself, and the parent a foreign key in its
    /// key refers to. Returns whether anything was replaced.
    pub(crate) fn redirect_key(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        row_pks: &mut Map<String, JsonValue>,
    ) -> Result<bool> {
        if self.survivors.is_empty() {
            return Ok(false);
        }
        let foreign_keys: Vec<ForeignKey> = self
            .foreign_keys(tx)?
            .iter()
            .filter(|fk| fk.child == table && fk.from.iter().all(|c| row_pks.contains_key(c)))
            .cloned()
            .collect();
        let mut redirected = false;
        for _ in 0..MAX_CHAIN {
            let mut changed = false;
            if let Some(survivor) = self.survivor(table, row_pks) {
                *row_pks = survivor;
                changed = true;
            }
            for fk in &foreign_keys {
                let parent = fk.parent_key(row_pks);
                if let Some(survivor) = self.survivor(&fk.parent, &parent) {
                    fk.point_at(row_pks, &survivor);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
            redirected = true;
        }
        Ok(redirected)
    }

    /// Why `plan` may not be written yet, as the constraint error the
    /// policy gets: it writes into a survivor or lands a new merge record
    /// and the policy has no local signer, or the record's survivor is not
    /// on this store and was not deleted. `None` if it may.
    pub(crate) fn blocked(
        &self,
        tx: &Transaction<'_>,
        has_signer: bool,
        plan: &PlannedWrite<'_>,
    ) -> Result<Option<rusqlite::Error>> {
        if plan.redirected && !has_signer {
            return Ok(Some(constraint(
                "a merged row's change needs a local signer",
            )));
        }
        let Some((table, _, survivor)) = new_record(plan) else {
            return Ok(None);
        };
        if !has_signer {
            return Ok(Some(constraint("a merge record needs a local signer")));
        }
        let Some(survivor) = sorted(&survivor).and_then(|s| serde_json::from_str(&s).ok()) else {
            return Ok(None);
        };
        let survivor = self.survivor(&table, &survivor).unwrap_or(survivor);
        if present_or_deleted(tx, &table, &survivor)? {
            return Ok(None);
        }
        Ok(Some(constraint(
            "a merge record's survivor is not here yet",
        )))
    }

    /// Notes a row this round wrote: a new merge record, a write the
    /// redirect sent to a survivor, or a row whose foreign keys may name a
    /// row merged before.
    pub(crate) fn written(&mut self, plan: &PlannedWrite<'_>) -> Result<()> {
        if let Some((table, merged, survivor)) = new_record(plan) {
            self.insert(&table, &merged, &survivor);
            self.new.push((table, merged, survivor));
        }
        if plan.redirected {
            let columns = plan.staged.iter().map(|s| s.change.column_name.clone());
            self.moved
                .add(plan.table_name, &plan.schema, &plan.row_pks, columns)?;
        }
        if !self.survivors.is_empty() {
            self.written
                .push((plan.table_name.to_string(), plan.row_pks.clone()));
        }
        Ok(())
    }

    /// Moves the stored row `merged` of `table` into `survivor` now; see
    /// [`fan_out::absorb`].
    pub(super) fn absorb(
        &mut self,
        tx: &Transaction<'_>,
        table: &str,
        merged: &str,
        survivor: &str,
    ) -> Result<()> {
        let (Some(merged), Some(survivor)) = (parse(merged), parse(survivor)) else {
            return Ok(());
        };
        fan_out::absorb(tx, table, &merged, &survivor, &mut self.moved)
    }

    /// The end of a round, after its writes and deletes: runs the fan-out
    /// of every new record, rewrites the foreign keys of the written rows
    /// that name a merged row, then signs and queues every moved cell.
    pub(crate) fn finish(
        mut self,
        tx: &Transaction<'_>,
        hlc_service: &HlcService,
        signer: Option<&dyn SignatureProvider>,
    ) -> Result<()> {
        if self.new.is_empty() && self.written.is_empty() && self.moved.is_empty() {
            return Ok(());
        }
        let Some(signer) = signer else {
            // Nothing that needs a signature got this far without one.
            return Ok(());
        };
        let foreign_keys = self.foreign_keys(tx)?.to_vec();
        for (table, merged, survivor) in std::mem::take(&mut self.new) {
            let (Some(merged), Some(survivor)) = (parse(&merged), parse(&survivor)) else {
                continue;
            };
            let survivor = self.survivor(&table, &survivor).unwrap_or(survivor);
            fan_out::absorb(tx, &table, &merged, &survivor, &mut self.moved)?;
            references::rewrite_references(
                tx,
                &foreign_keys,
                &table,
                &merged,
                &survivor,
                &mut self.moved,
            )?;
        }
        for (table, row_pks) in std::mem::take(&mut self.written) {
            for fk in foreign_keys.iter().filter(|fk| fk.child == table) {
                let Some(parent) = references::referenced(tx, fk, &row_pks)? else {
                    continue;
                };
                if let Some(survivor) = self.survivor(&fk.parent, &parent) {
                    references::point_row_at(tx, fk, &row_pks, &survivor, &mut self.moved)?;
                }
            }
        }
        let delivery = match self.delivery.take() {
            Some(delivery) => delivery,
            None => hlc_service
                .new_timestamp_and_persist(tx)
                .map_err(DatabaseError::from)?
                .to_string(),
        };
        self.moved.sign_and_queue(tx, signer, &delivery)
    }
}

/// The merge record a write inserts on this store: `(table, merged,
/// survivor)`. `None` for any other write.
fn new_record(plan: &PlannedWrite<'_>) -> Option<(String, String, String)> {
    if plan.table_name != MERGED_ROWS_TABLE || plan.exists {
        return None;
    }
    let text = |column: &str| plan.row_pks.get(column)?.as_str().map(str::to_string);
    let survivor = plan
        .staged
        .iter()
        .find(|s| s.change.column_name == "survivor_pks")?
        .value
        .clone();
    let rusqlite::types::Value::Text(survivor) = survivor else {
        return None;
    };
    Some((text("table_name")?, text("merged_pks")?, survivor))
}

/// Whether row `key` of `table` is on this store, or its delete is. A
/// table this store does not have holds nothing to wait for.
fn present_or_deleted(
    tx: &Transaction<'_>,
    table: &str,
    key: &Map<String, JsonValue>,
) -> Result<bool> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    let Some((where_clause, values)) = build_pk_where_from_map(key) else {
        return Ok(true);
    };
    if exists.is_none() || !is_safe_identifier(table) {
        return Ok(true);
    }
    let params = ValueConverter::convert_params(&values)?;
    let present: Option<i64> = tx
        .query_row(
            &format!("SELECT 1 FROM \"{table}\" WHERE {where_clause}"),
            rusqlite::params_from_iter(params.iter()),
            |row| row.get(0),
        )
        .optional()?;
    if present.is_some() {
        return Ok(true);
    }
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT row_pks FROM {DELETED_ROWS_TABLE} WHERE table_name = ?1"
    ))?;
    let deleted = stmt
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(deleted
        .iter()
        .any(|row_pks| parse(row_pks).as_ref() == Some(key)))
}

fn parse(key: &str) -> Option<Map<String, JsonValue>> {
    serde_json::from_str(key).ok()
}

/// A key as a JSON object with sorted keys, so two spellings of one key
/// compare equal.
fn sorted(key: &str) -> Option<String> {
    serde_json::to_string(&parse(key)?).ok()
}

fn constraint(reason: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE),
        Some(reason.to_string()),
    )
}
