//! Two stores claiming one `UNIQUE` value for different rows.
//!
//! Each store wrote its own row, so no cell has two writes and per-cell LWW
//! keeps both claims; the index forbids exactly that combination. The newer
//! claim wins, as LWW decides everywhere else. A claim is the index's
//! columns of a row; its HLC is the newest HLC among them.
//!
//! Normally the store that already holds the newer claim acts: when the older
//! claim reaches it, it writes that row with the claim's columns `NULL`,
//! stamps them as a write of its own and signs them with the policy's
//! [`super::ApplyPolicy::local_signer`], so the clear reaches and verifies
//! on every store. A policy without a local signer clears nothing.
//! A store that holds the older claim and receives the newer one does not
//! clear anything: the newer claim is held, as any write a constraint
//! refuses, until the clear arrives and frees the value. Clearing there
//! would be wrong when the claims are not concurrent at all: a store that
//! moved the value from one row to another in two transactions is seen
//! claiming it before its release arrives, and a clear stamped now would
//! override that release. For opposite winners across disjoint indexes
//! of the same two rows, both stores would wait forever. Resolve those
//! together under one stamp when cross-row writes are authorized.
//!
//! The clear records the values it displaced as a conflict ([`super::conflict`])
//! in the same local write, so the two travel together.
//!
//! A claim can only be cleared through a nullable column, since `NULL`s
//! never collide. A collision on a merge index (`_merge`) is never cleared
//! and records no conflict: the two rows merge ([`super::merge`]). An index
//! whose columns are all `NOT NULL`, a partial index and an expression
//! index are left alone: their collision keeps going to the apply policy,
//! which holds the row. Setup refuses all of them.

mod crossed;

use rusqlite::types::Value as SqlValue;
use rusqlite::{ToSql, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::apply::conflict::{DisplacedCell, DisplacedClaim};
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::apply::row::parse_column_hlcs;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{compare_hlc_strings, hlc_max};
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::shipped_hlc;
use crate::crdt::trigger::ColumnInfo;
use crate::crdt::unique_index::{unique_indexes, UniqueIndex};
use crate::db::core::{convert_value_ref_to_json, ValueConverter};
use crate::error::Result;
use crate::signature::SignatureProvider;

/// What resolving one collision left to do once the write lands.
#[derive(Default)]
pub(super) struct Cleared {
    /// Columns of the written row whose claim lost; written as `NULL` and
    /// to be stamped as a local write, newer than `newest_seen`.
    pub columns: Vec<String>,
    pub newest_seen: Option<String>,
    /// One per resolved index: the claim the clear displaced.
    pub displaced: Vec<DisplacedClaim>,
}

impl Cleared {
    /// Apply the planned NULLs only after the policy has granted permission.
    /// The replaced values are kept for the constraint hook.
    pub(super) fn stage(&self, plan: &mut PlannedWrite<'_>) {
        for column in &self.columns {
            if let Some(staged) = plan
                .staged
                .iter_mut()
                .find(|s| s.change.column_name == *column)
            {
                let value = std::mem::replace(&mut staged.value, SqlValue::Null);
                staged.sent.get_or_insert(value);
            } else if plan.exists && !plan.unique_clear_columns.contains(column) {
                plan.unique_clear_columns.push(column.clone());
            }
        }
    }
}

/// How one collision of a planned write can be resolved.
pub(super) enum Resolution {
    /// The claim `plan` writes is the older one and is written as `NULL`.
    Cleared,
    /// The two rows each lose a different claim.
    Crossed(Box<crossed::Pair>),
    /// The collision is on a merge index: the rows merge, `holder` being
    /// the canonical key of the stored row (see [`super::merge`]).
    Merge { holder: String },
    /// Nothing this store may resolve; the write goes to the apply policy.
    Unresolved,
}

/// Resolves the collision that refused `plan` on one of its table's
/// `UNIQUE` indexes. Merge stable identities first. Collect the losing
/// nullable columns in `cleared` to stamp once the write has landed.
pub(super) fn resolve(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
    cleared: &mut Cleared,
) -> Result<Resolution> {
    let mut indexes = unique_indexes(tx, plan.table_name)?;
    // Identity determines which row owns any displaced ordinary claim.
    indexes.sort_by_key(|index| !index.is_merge);
    let mut losses = Vec::new();
    let mut wins = Vec::new();
    let mut equal = Vec::new();
    for index in indexes
        .into_iter()
        .filter(|i| !i.partial && !i.has_expression)
    {
        let Some(claim) = incoming_claim(tx, plan, &index)? else {
            continue;
        };
        let Some(holder) = holder_of(
            tx,
            plan.table_name,
            &plan.schema,
            &plan.where_clause,
            &plan.pk_values,
            &index,
            &claim.values(),
        )?
        else {
            continue;
        };
        if index.is_merge {
            // An existing row taking a different row's identity may be the
            // second half of a transfer whose release is still in flight.
            if plan.exists && !plan.into_survivor && claim.hlc != holder.claim_hlc {
                return Ok(Resolution::Unresolved);
            }
            return Ok(Resolution::Merge {
                holder: holder.row_key,
            });
        }
        // A claim made entirely from primary-key columns has no cell HLC.
        // That is enough to identify a merge collision, but not enough to
        // choose an older ordinary UNIQUE claim to clear.
        let Some(claim_hlc) = claim.hlc.as_deref() else {
            return Ok(Resolution::Unresolved);
        };
        if index.nullable.is_empty() {
            return Ok(Resolution::Unresolved);
        }
        let Some(held) = holder.claim_hlc.as_deref() else {
            return Ok(Resolution::Unresolved);
        };
        match compare_hlc_strings(claim_hlc, held) {
            std::cmp::Ordering::Equal => equal.push(index),
            std::cmp::Ordering::Greater => wins.push((index, claim, holder)),
            std::cmp::Ordering::Less => losses.push((index, claim, holder)),
        }
    }

    // A lower claim on one index can also free a value that collides on an
    // index whose claim HLC is equal. Defer that decision until all proposed
    // clears are known; otherwise an earlier index order can strand a write
    // that the clear would make valid.
    if equal.iter().any(|index| {
        !index.nullable.iter().any(|column| {
            cleared.columns.contains(column)
                || losses
                    .iter()
                    .any(|(loss, _, _)| loss.nullable.contains(column))
        })
    }) {
        return Ok(Resolution::Unresolved);
    }

    let crossed = if wins.is_empty() {
        None
    } else {
        // A single incoming win can be a reordered transfer. Only the
        // mutual wait between the same two rows is safe to break here.
        if wins.len() != 1 || losses.len() != 1 || !cleared.columns.is_empty() {
            return Ok(Resolution::Unresolved);
        }
        let (index, claim, holder) = wins.remove(0);
        let (other, _, loser) = &losses[0];
        if holder.row_key != loser.row_key
            || index
                .columns
                .iter()
                .any(|c| other.columns.iter().any(|d| d.name == c.name))
        {
            return Ok(Resolution::Unresolved);
        }
        cleared.newest_seen = claim.hlc;
        Some(crossed::Pair::new(index, holder))
    };
    if let Some((index, claim, holder)) = losses.into_iter().next() {
        let newest_seen = holder.claim_hlc.expect("ordered holder");
        cleared.displaced.push(DisplacedClaim {
            index_name: index.name.clone(),
            winner_pks: holder.row_key,
            cells: claim
                .cells
                .into_iter()
                .filter(|cell| index.nullable.contains(&cell.column))
                .collect(),
            claim_hlc: claim.hlc.expect("ordered claim"),
        });
        cleared.columns.extend(index.nullable);
        cleared.newest_seen = hlc_max(
            [newest_seen.as_str()]
                .into_iter()
                .chain(cleared.newest_seen.as_deref()),
        )
        .map(str::to_string);
        return Ok(match crossed {
            Some(pair) => Resolution::Crossed(Box::new(pair)),
            None => Resolution::Cleared,
        });
    }
    Ok(Resolution::Unresolved)
}

/// Sets the cleared columns of the written row to `NULL`, stamps them as a
/// write of this store and signs them with `signer`; see [`Cleared`].
/// Return the stored key so the conflict uses the same identity as the signature.
pub(super) fn stamp_cleared(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    plan: &PlannedWrite<'_>,
    cleared: &Cleared,
    stamp: &LocalStamp,
) -> Result<String> {
    let row_key = written_row_key(tx, plan)?;
    let row = LocalRow {
        table_name: plan.table_name,
        row_key: &row_key,
        where_clause: &plan.where_clause,
        pk_values: &plan.pk_values,
        row_hlc: &plan.row_hlc,
        has_sigs_column: plan.has_sigs_column,
    };
    let cells: Vec<(String, SqlValue)> = cleared
        .columns
        .iter()
        .map(|column| (column.clone(), SqlValue::Null))
        .collect();
    write_local_cells(tx, signer, &row, &cells, stamp)?;
    Ok(row_key)
}

/// The canonical row key as SQLite stored it after applying `plan`.
fn written_row_key(tx: &Transaction<'_>, plan: &PlannedWrite<'_>) -> Result<String> {
    let keys: Vec<_> = plan.schema.iter().filter(|column| column.is_pk).collect();
    let columns = keys
        .iter()
        .map(|column| format!("\"{}\"", column.name.replace('\"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {columns} FROM \"{}\" WHERE {} LIMIT 1",
        plan.table_name, plan.where_clause
    );
    let params = ValueConverter::convert_params(&plan.pk_values)?;
    let values: Vec<SqlValue> =
        tx.query_row(&sql, rusqlite::params_from_iter(params.iter()), |row| {
            (0..keys.len()).map(|index| row.get(index)).collect()
        })?;
    let values: Vec<JsonValue> = values
        .iter()
        .map(ValueConverter::rusqlite_value_to_json)
        .collect();
    Ok(row_key_json(
        keys.iter()
            .map(|column| column.name.as_str())
            .zip(values.iter()),
    )?)
}

/// The non-NULL cells `plan` writes into `index`'s columns and, when those
/// cells have one, the HLC of that claim. A merge-index claim may have no
/// HLC when all its columns are primary-key columns.
struct Claim {
    cells: Vec<DisplacedCell>,
    hlc: Option<String>,
}

impl Claim {
    fn values(&self) -> Vec<SqlValue> {
        self.cells.iter().map(|cell| cell.value.clone()).collect()
    }
}

fn incoming_claim(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
    index: &UniqueIndex,
) -> Result<Option<Claim>> {
    let mut cells = Vec::with_capacity(index.columns.len());
    for column in &index.columns {
        if plan.unique_clear_columns.contains(&column.name) {
            return Ok(None);
        }
        let staged = plan
            .staged
            .iter()
            .find(|s| s.change.column_name == column.name);
        let cell = match staged {
            Some(staged) => DisplacedCell {
                column: column.name.clone(),
                value: staged.value.clone(),
                hlc: Some(staged.change.hlc_timestamp.clone()),
                sig: staged.change.sig.clone(),
            },
            None if plan.exists => stored_cell(
                tx,
                plan.table_name,
                &plan.where_clause,
                &plan.pk_values,
                &column.name,
            )?,
            None => DisplacedCell {
                column: column.name.clone(),
                value: match plan.row_pks.get(&column.name) {
                    Some(value) => ValueConverter::convert_params(std::slice::from_ref(value))?
                        .into_iter()
                        .next()
                        .unwrap_or(SqlValue::Null),
                    None => SqlValue::Null,
                },
                hlc: None,
                sig: None,
            },
        };
        if cell.value == SqlValue::Null {
            return Ok(None);
        }
        cells.push(cell);
    }
    let hlc = hlc_max(cells.iter().filter_map(|cell| cell.hlc.as_deref())).map(str::to_string);
    Ok(Some(Claim { cells, hlc }))
}

/// The stored cell `column` of the selected row, with the HLC the
/// scanner ships for it and its signature.
fn stored_cell(
    tx: &Transaction<'_>,
    table_name: &str,
    where_clause: &str,
    pk_values: &[JsonValue],
    column: &str,
) -> Result<DisplacedCell> {
    let params = ValueConverter::convert_params(pk_values)?;
    let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let (value, row_hlc, map, sigs): (SqlValue, Option<String>, Option<String>, Option<String>) =
        tx.query_row(
            &format!(
                "SELECT \"{column}\", {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}, \
                 {COLUMN_SIGS_COLUMN} FROM \"{}\" WHERE {}",
                table_name, where_clause
            ),
            refs.as_slice(),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    let map = parse_column_hlcs(map.as_deref(), table_name)?;
    let own = map.get(column).and_then(JsonValue::as_str);
    let hlc = shipped_hlc(own, row_hlc.as_deref(), map.is_empty()).map(str::to_string);
    let sig = sigs
        .and_then(|sigs| serde_json::from_str::<serde_json::Map<String, JsonValue>>(&sigs).ok())
        .and_then(|mut sigs| sigs.remove(column))
        .filter(|sig| !sig.is_null());
    Ok(DisplacedCell {
        column: column.to_string(),
        value,
        hlc,
        sig,
    })
}

/// Another row holding `values` in `index`'s columns: its canonical row key
/// and the HLC of its claim (`None` if it carries none).
pub(in crate::crdt::apply) struct Holder {
    row_hlc: String,
    pub(in crate::crdt::apply) row_key: String,
    pub(in crate::crdt::apply) claim_hlc: Option<String>,
}

/// The row other than the one `where_clause` selects that holds `values`
/// in `index`'s columns.
pub(in crate::crdt::apply) fn holder_of(
    tx: &Transaction<'_>,
    table_name: &str,
    schema: &[ColumnInfo],
    where_clause: &str,
    pk_values: &[JsonValue],
    index: &UniqueIndex,
    values: &[SqlValue],
) -> Result<Option<Holder>> {
    let matches: Vec<String> = index
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "{} COLLATE {} = ?{}",
                quote_identifier(&c.name),
                quote_identifier(&c.collation),
                i + 1
            )
        })
        .collect();
    let keys: Vec<&str> = schema
        .iter()
        .filter(|c| c.is_pk)
        .map(|c| c.name.as_str())
        .collect();
    let key_list: String = keys
        .iter()
        .map(|key| format!(", {}", quote_identifier(key)))
        .collect();
    let sql = format!(
        "SELECT {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}{key_list} FROM \"{}\" \
         WHERE {} AND NOT ({}) LIMIT 1",
        table_name,
        matches.join(" AND "),
        where_clause
    );
    let pk_params = ValueConverter::convert_params(pk_values)?;
    let mut params: Vec<&dyn ToSql> = values.iter().map(|v| v as &dyn ToSql).collect();
    params.extend(pk_params.iter().map(|v| v as &dyn ToSql));
    let found = tx.query_row(&sql, params.as_slice(), |row| {
        let key_values = (0..keys.len())
            .map(|i| Ok(convert_value_ref_to_json(row.get_ref(i + 2)?)))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
            key_values,
        ))
    });
    let (row_hlc, map, key_values) = match found {
        Ok(found) => found,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let map = parse_column_hlcs(map.as_deref(), table_name)?;
    let claim_hlc = hlc_max(index.columns.iter().filter_map(|column| {
        let own = map.get(&column.name).and_then(JsonValue::as_str);
        shipped_hlc(own, row_hlc.as_deref(), map.is_empty())
    }))
    .map(str::to_string);
    let key_values = key_values
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let row_key = row_key_json(keys.into_iter().zip(key_values.iter()))?;
    Ok(Some(Holder {
        row_key,
        claim_hlc,
        row_hlc: row_hlc.unwrap_or_default(),
    }))
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
