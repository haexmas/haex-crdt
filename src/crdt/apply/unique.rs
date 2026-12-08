//! Two stores claiming one `UNIQUE` value for different rows.
//!
//! Each store wrote its own row, so no cell has two writes and per-cell LWW
//! keeps both claims; the index forbids exactly that combination. The newer
//! claim wins, as LWW decides everywhere else. A claim is the index's
//! columns of a row; its HLC is the newest HLC among them.
//!
//! Only a store that already holds the newer claim acts: when the older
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
//! override that release.
//!
//! A claim can only be cleared through a nullable column, since `NULL`s
//! never collide. An index whose columns are all `NOT NULL`, a partial
//! index and an expression index are left alone: their collision keeps
//! going to the apply policy, which holds the row.

use rusqlite::types::Value as SqlValue;
use rusqlite::{ToSql, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::apply::phase::PlannedWrite;
use crate::crdt::apply::row::parse_column_hlcs;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::{compare_hlc_strings, hlc_is_newer, hlc_max, HlcService};
use crate::crdt::resend;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::shipped_hlc;
use crate::crdt::sign::commit::sign_stored_columns;
use crate::crdt::sign::pending::PendingColumn;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;
use crate::table_names::TABLE_CRDT_DIRTY_TABLES;

/// A `UNIQUE` index over plain columns, with the ones that may be `NULL`.
struct UniqueIndex {
    columns: Vec<UniqueColumn>,
    nullable: Vec<String>,
}

/// A plain column in a unique index and the collation used by that index.
struct UniqueColumn {
    name: String,
    collation: String,
}

/// What resolving one collision left to do once the write lands.
#[derive(Default)]
pub(super) struct Cleared {
    /// Columns of the written row whose claim lost; written as `NULL` and
    /// to be stamped as a local write, newer than `newest_seen`.
    pub columns: Vec<String>,
    pub newest_seen: Option<String>,
}

/// Resolves the collision that refused `plan` on one of its table's
/// `UNIQUE` indexes, if the claim `plan` writes is the older one: it is
/// written as `NULL` instead, and `cleared` collects those columns to stamp
/// once the write has landed. Returns `false` if there is nothing this
/// store may resolve; the write then goes to the apply policy as before.
pub(super) fn resolve(
    tx: &Transaction<'_>,
    plan: &mut PlannedWrite<'_>,
    cleared: &mut Cleared,
) -> Result<bool> {
    for index in unique_indexes(tx, plan.table_name)? {
        let Some(claim) = incoming_claim(tx, plan, &index)? else {
            continue;
        };
        let Some(holder) = holder_of(tx, plan, &index, &claim.values)? else {
            continue;
        };
        if index.nullable.is_empty() {
            return Ok(false);
        }
        let newest_seen = hlc_max(
            [claim.hlc.as_str()]
                .into_iter()
                .chain(holder.claim_hlc.as_deref()),
        )
        .unwrap_or(&claim.hlc)
        .to_string();
        let incoming_wins = holder
            .claim_hlc
            .as_deref()
            .is_none_or(|held| hlc_is_newer(&claim.hlc, held));
        if holder
            .claim_hlc
            .as_deref()
            .is_some_and(|held| compare_hlc_strings(&claim.hlc, held).is_eq())
        {
            // Equal claims cannot be resolved symmetrically: both replicas
            // would clear their own row. Let the policy hold the collision.
            return Ok(false);
        }
        if incoming_wins {
            return Ok(false);
        }
        for staged in plan.staged.iter_mut() {
            if index.nullable.contains(&staged.change.column_name) {
                staged.value = SqlValue::Null;
            }
        }
        for column in &index.nullable {
            if plan.exists
                && !plan
                    .staged
                    .iter()
                    .any(|staged| staged.change.column_name == *column)
                && !plan.unique_clear_columns.contains(column)
            {
                plan.unique_clear_columns.push(column.clone());
            }
            if !cleared.columns.contains(column) {
                cleared.columns.push(column.clone());
            }
        }
        cleared.newest_seen = hlc_max(
            [newest_seen.as_str()]
                .into_iter()
                .chain(cleared.newest_seen.as_deref()),
        )
        .map(str::to_string);
        return Ok(true);
    }
    Ok(false)
}

/// Sets the cleared columns of the written row to `NULL`, stamps them as a
/// write of this store and signs them with `signer`; see [`Cleared`].
/// Returns how many cells it cleared.
pub(super) fn stamp_cleared(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    signer: &dyn SignatureProvider,
    plan: &PlannedWrite<'_>,
    cleared: Cleared,
) -> Result<usize> {
    let Some(newest_seen) = cleared.newest_seen else {
        return Ok(0);
    };
    let stamp = hlc_service
        .timestamp_after_and_persist(tx, &newest_seen)
        .map_err(DatabaseError::from)?
        .to_string();
    clear_and_stamp(tx, plan, &cleared.columns, &stamp)?;
    let delivery = hlc_service
        .new_timestamp_and_persist(tx)
        .map_err(DatabaseError::from)?
        .to_string();
    let row_key = row_key_json(
        plan.schema
            .iter()
            .filter(|c| c.is_pk)
            .filter_map(|c| Some((c.name.as_str(), plan.row_pks.get(&c.name)?))),
    )?;
    for column in &cleared.columns {
        resend::queue_local_write(tx, plan.table_name, &row_key, column, &delivery)?;
    }
    if plan.has_sigs_column {
        let row_key = row_key_json(
            plan.schema
                .iter()
                .filter(|c| c.is_pk)
                .filter_map(|c| Some((c.name.as_str(), plan.row_pks.get(&c.name)?))),
        )?;
        sign_stored_columns(
            tx,
            signer,
            cleared.columns.iter().map(|column| PendingColumn {
                table: plan.table_name.to_string(),
                row_key: row_key.clone(),
                column: column.clone(),
            }),
        )?;
    }
    Ok(cleared.columns.len())
}

/// The values `plan` writes into `index`'s columns, and the HLC of that
/// claim; `None` if the write claims nothing there (it touches none of the
/// columns, or one of them stays `NULL`).
struct Claim {
    values: Vec<SqlValue>,
    hlc: String,
}

fn incoming_claim(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
    index: &UniqueIndex,
) -> Result<Option<Claim>> {
    let mut values = Vec::with_capacity(index.columns.len());
    let mut hlcs: Vec<String> = Vec::new();
    for column in &index.columns {
        if plan.unique_clear_columns.contains(&column.name) {
            return Ok(None);
        }
        let staged = plan
            .staged
            .iter()
            .find(|s| s.change.column_name == column.name);
        let value = match staged {
            Some(staged) => {
                hlcs.push(staged.change.hlc_timestamp.clone());
                staged.value.clone()
            }
            None if plan.exists => {
                let (value, hlc) = stored_cell(tx, plan, &column.name)?;
                hlcs.extend(hlc);
                value
            }
            None if plan.exists => unreachable!("existing unstaged columns are read above"),
            None => match plan.row_pks.get(&column.name) {
                Some(value) => ValueConverter::convert_params(std::slice::from_ref(value))?
                    .into_iter()
                    .next()
                    .unwrap_or(SqlValue::Null),
                None => SqlValue::Null,
            },
        };
        if value == SqlValue::Null {
            return Ok(None);
        }
        values.push(value);
    }
    Ok(hlc_max(hlcs.iter().map(String::as_str)).map(|hlc| Claim {
        values,
        hlc: hlc.to_string(),
    }))
}

/// The stored value of `column` in the row `plan` writes, with the HLC the
/// scanner ships for it.
fn stored_cell(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
    column: &str,
) -> Result<(SqlValue, Option<String>)> {
    let params = ValueConverter::convert_params(&plan.pk_values)?;
    let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let (value, row_hlc, map): (SqlValue, Option<String>, Option<String>) = tx.query_row(
        &format!(
            "SELECT \"{column}\", {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN} FROM \"{}\" WHERE {}",
            plan.table_name, plan.where_clause
        ),
        refs.as_slice(),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let map = parse_column_hlcs(map.as_deref(), plan.table_name)?;
    let own = map.get(column).and_then(JsonValue::as_str);
    let hlc = shipped_hlc(own, row_hlc.as_deref(), map.is_empty()).map(str::to_string);
    Ok((value, hlc))
}

/// Another row holding `values` in `index`'s columns, by the HLC of its
/// claim (`None` if it carries none).
struct Holder {
    claim_hlc: Option<String>,
}

fn holder_of(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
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
    let sql = format!(
        "SELECT {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN} FROM \"{}\" \
         WHERE {} AND NOT ({}) LIMIT 1",
        plan.table_name,
        matches.join(" AND "),
        plan.where_clause
    );
    let pk_params = ValueConverter::convert_params(&plan.pk_values)?;
    let mut params: Vec<&dyn ToSql> = values.iter().map(|v| v as &dyn ToSql).collect();
    params.extend(pk_params.iter().map(|v| v as &dyn ToSql));
    let found = tx.query_row(&sql, params.as_slice(), |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ))
    });
    let (row_hlc, map) = match found {
        Ok(found) => found,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let map = parse_column_hlcs(map.as_deref(), plan.table_name)?;
    let claim_hlc = hlc_max(index.columns.iter().filter_map(|column| {
        let own = map.get(&column.name).and_then(JsonValue::as_str);
        shipped_hlc(own, row_hlc.as_deref(), map.is_empty())
    }))
    .map(str::to_string);
    Ok(Some(Holder { claim_hlc }))
}

/// Sets `columns` of the written row to `NULL` with `stamp` as their HLC,
/// raises the row HLC to `stamp` if it is newer, and marks the table for
/// the next scan, which ships the clear. The signatures are written after.
fn clear_and_stamp(
    tx: &Transaction<'_>,
    plan: &PlannedWrite<'_>,
    columns: &[String],
    stamp: &str,
) -> Result<()> {
    let row_hlc = hlc_max(
        [stamp, plan.row_hlc.as_str()]
            .into_iter()
            .filter(|hlc| !hlc.is_empty()),
    )
    .unwrap_or(stamp);
    // `?1` is the row HLC and `?2` the stamp; the bare `?` of the WHERE
    // clause number on from 3.
    let cleared: String = columns
        .iter()
        .map(|c| format!("\"{c}\" = NULL, "))
        .collect();
    let paths: String = columns.iter().map(|c| format!(", '$.{c}', ?2")).collect();
    let sql = format!(
        "UPDATE \"{}\" SET {cleared}{HLC_TIMESTAMP_COLUMN} = ?1, \
         {COLUMN_HLCS_COLUMN} = json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'){paths}) \
         WHERE {}",
        plan.table_name, plan.where_clause
    );
    let pk_params = ValueConverter::convert_params(&plan.pk_values)?;
    let mut params: Vec<&dyn ToSql> = vec![&row_hlc, &stamp];
    params.extend(pk_params.iter().map(|v| v as &dyn ToSql));
    let changed = tx.execute(&sql, params.as_slice())?;
    if changed != 1 {
        return Err(DatabaseError::ValidationError {
            reason: format!(
                "UNIQUE clear expected to update one row in '{}' but updated {changed}",
                plan.table_name
            ),
        }
        .into());
    }
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified) \
             VALUES (?1, datetime('now')) \
             ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified"
        ),
        [plan.table_name],
    )?;
    Ok(())
}

/// The table's `UNIQUE` indexes over plain columns, primary key and partial
/// indexes left out.
fn unique_indexes(tx: &Transaction<'_>, table_name: &str) -> Result<Vec<UniqueIndex>> {
    let names: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT name FROM pragma_index_list(?1) \
             WHERE \"unique\" = 1 AND origin <> 'pk' AND partial = 0",
        )?;
        let rows = stmt.query_map([table_name], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut indexes = Vec::with_capacity(names.len());
    for name in names {
        let columns: Vec<(Option<String>, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT name, coll FROM pragma_index_xinfo(?1) \
				 WHERE key = 1 ORDER BY seqno",
            )?;
            let rows = stmt.query_map([&name], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let Some(columns) = columns
            .into_iter()
            .map(|(name, collation)| {
                Some(UniqueColumn {
                    name: name?,
                    collation: collation?,
                })
            })
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let nullable = {
            let mut stmt =
                tx.prepare("SELECT name, pk FROM pragma_table_info(?1) WHERE \"notnull\" = 0")?;
            let rows = stmt.query_map([table_name], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? > 0))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(c, is_pk)| !is_pk && columns.iter().any(|column| &column.name == c))
                .map(|(column, _)| column)
                .collect()
        };
        indexes.push(UniqueIndex { columns, nullable });
    }
    Ok(indexes)
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
