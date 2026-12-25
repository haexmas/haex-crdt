//! Delete-log fan-out and resurrection defense.
//!
//! Delete-log entries live in [`DELETED_ROWS_TABLE`] as ordinary CRDT rows;
//! they arrive at a peer through the regular apply pipeline like any other
//! column change. What this module adds is the second half: taking the
//! delete-log rows the pipeline just wrote and issuing the corresponding
//! `DELETE` against the target business tables — while respecting LWW
//! semantics so a row that was inserted or updated *after* the delete does
//! not vanish (see [`should_propagate_delete`]).
//!
//! A merge's delete names the survivor in `merged_into` (spec 011). It
//! propagates after the round's other writes, so the survivor shipped with
//! it is here, and a row it deletes is first merged into that survivor.
//!
//! The mirror problem — an insert arriving *after* a shadowing delete —
//! is handled at the insert site via [`insert_suppressed_by_deletes`] so
//! the shadow decision uses a preloaded snapshot rather than a per-insert
//! query.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, Transaction};
use serde_json::Value as JsonValue;

use crate::crdt::apply::canonicalize_json;
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN, MERGED_INTO_COLUMN,
};
use crate::crdt::hlc::{compare_hlc_strings, hlc_is_newer, HlcService};
use crate::crdt::resend;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::{get_table_schema, is_safe_identifier};
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::Error;

use super::grouping::build_pk_where_from_map;
use super::merge::{MergeOnDeleteOutcome, Merges};
use super::report::{ApplyOutcome, ApplyReport};
use super::resurrect::{columns_to_resend, newest_shipped_hlc, shipped_columns, shipped_hlcs};
use super::row::fetch_existing_hlcs;

/// Decide whether to honour a delete-log entry, given the HLC of the entry
/// and the HLC of the target row currently in the table (if any).
///
/// CRDT semantics: a delete is a timestamped operation. If the target row
/// carries an HLC strictly newer than the delete-log entry, the row was
/// inserted or updated *after* the delete and must be kept — that is a
/// "resurrection" and must NOT be dropped. Row-absent → propagate is a
/// no-op DELETE (safe).
///
/// The apply pipeline passes the newest HLC the row's columns ship with,
/// not its row-level HLC: the row-level HLC also moves on an update that
/// changes no value, which brings the row back on no peer.
pub fn should_propagate_delete(delete_log_hlc: &str, target_row_hlc: Option<&str>) -> bool {
    match target_row_hlc {
        None => true,
        Some(target) => compare_hlc_strings(target, delete_log_hlc) != std::cmp::Ordering::Greater,
    }
}

/// True if a delete-log entry at `delete_hlc` shadows an insert at
/// `insert_hlc` — the insert is NOT strictly newer, so applying it would
/// resurrect a deleted row. Sibling of [`should_propagate_delete`] with the
/// tie-break favoring the delete (`>=` shadows).
pub fn delete_shadows_insert(delete_hlc: &str, insert_hlc: &str) -> bool {
    compare_hlc_strings(insert_hlc, delete_hlc) != std::cmp::Ordering::Greater
}

/// Snapshot of every delete-log entry currently on disk, indexed by target
/// table name. Values are `(parsed_row_pks_map, delete_hlc)` pairs so the
/// insert-site check can compare against a live snapshot without re-parsing
/// the JSON `row_pks` per candidate.
///
/// Entries with a NULL row-level HLC are skipped: they cannot participate
/// in an HLC comparison so treating them as absent is safer than assigning
/// a default that could shadow an unrelated insert.
pub type DeleteShadowMap = HashMap<String, Vec<(serde_json::Map<String, JsonValue>, String)>>;

/// Load the whole delete-log into a per-table shadow map once, before the
/// per-row insert loop starts. Loading lazily per-table on first absent row
/// scales with the number of touched tables; loading once collapses the
/// whole apply pass to a single sweep. The caller's transaction (`tx`) is
/// the only writer to [`DELETED_ROWS_TABLE`] during apply, so the snapshot
/// stays consistent for the duration of one call.
pub fn load_delete_shadow_map(tx: &Transaction<'_>) -> Result<DeleteShadowMap, DatabaseError> {
    let mut map: DeleteShadowMap = HashMap::new();
    let mut stmt = tx
        .prepare(&format!(
            "SELECT table_name, row_pks, {HLC_TIMESTAMP_COLUMN} FROM \"{DELETED_ROWS_TABLE}\""
        ))
        .map_err(DatabaseError::from)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(DatabaseError::from)?;
    for r in rows {
        let (table_name, pks_str, del_hlc) = r.map_err(DatabaseError::from)?;
        if let (Some(del_hlc), Ok(pks_map)) = (
            del_hlc,
            serde_json::from_str::<serde_json::Map<String, JsonValue>>(&pks_str),
        ) {
            map.entry(table_name).or_default().push((pks_map, del_hlc));
        }
    }
    Ok(map)
}

/// True if an insert for `insert_pks` at `insert_hlc` must be suppressed
/// because a delete-log entry for the same row (parsed-map equality —
/// serializer- and order-agnostic) carries a shadowing HLC.
///
/// Match is type-strict (`serde_json::Value` equality): a PK serialized as
/// a JSON number on one side and a string on the other will NOT match. A
/// BLOB PK is the tagged `{"$blob_hex":…}` object on both sides — the
/// scanner and the BEFORE-DELETE trigger spell it identically — so it
/// matches like any other value. A miss here fails toward NOT suppressing
/// (status-quo resurrection), never toward a wrong suppression of a valid
/// write.
pub fn insert_suppressed_by_deletes(
    insert_pks: &serde_json::Map<String, JsonValue>,
    insert_hlc: &str,
    candidates: &[(serde_json::Map<String, JsonValue>, String)],
) -> bool {
    candidates.iter().any(|(del_pks, del_hlc)| {
        del_pks == insert_pks && delete_shadows_insert(del_hlc, insert_hlc)
    })
}

/// Apply pending delete-log entries to their target tables.
///
/// For each id in `delete_log_ids`, reads `(table_name, row_pks, delete_hlc)`
/// from [`DELETED_ROWS_TABLE`] and issues a `DELETE` on the target table.
/// The caller **MUST** have set `triggers_enabled = '0'` first, so the DELETE
/// does not re-append to the delete-log.
///
/// Malformed delete-log entries are skipped. A target-table read or DELETE
/// error is returned so the caller's transaction rolls back and the entry can
/// be retried on the next apply.
///
/// `delivery` is the one delivery HLC every row this apply keeps is queued
/// for resend under; the first kept row creates it, and a later call of the
/// same apply reuses it.
///
/// A winning delete whose entry names a survivor (`merged_into`, spec 011)
/// first merges the row into the survivor if this store can sign
/// (`can_merge`) and holds the survivor ([`Merges::merge_on_delete`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_deleted_rows_to_target_tables(
    tx: &Transaction<'_>,
    hlc_service: &HlcService,
    delete_log_ids: &HashSet<String>,
    delivery: &mut Option<String>,
    merges: &mut Merges,
    can_merge: bool,
    report: &mut ApplyReport,
) -> crate::error::Result<HashSet<String>> {
    let mut pending_merges = HashSet::new();
    for id in delete_log_ids {
        let entry = tx.query_row(
            &format!(
                "SELECT table_name, row_pks, {HLC_TIMESTAMP_COLUMN}, {MERGED_INTO_COLUMN} \
                 FROM \"{DELETED_ROWS_TABLE}\" WHERE id = ?1"
            ),
            params![id],
            |row| {
                let table_name: String = row.get(0)?;
                let row_pks: String = row.get(1)?;
                let delete_hlc: Option<String> = row.get(2)?;
                let merged_into: Option<String> = row.get(3)?;
                Ok((table_name, row_pks, delete_hlc, merged_into))
            },
        );
        let (target_table, row_pks_json, delete_hlc, merged_into) = match entry {
            Ok(r) => r,
            Err(rusqlite::Error::QueryReturnedNoRows) => continue,
            Err(e) => return Err(e.into()),
        };
        let Some(delete_hlc) = delete_hlc else {
            continue;
        };

        if !is_safe_identifier(&target_table) {
            continue;
        }

        let row_pks: serde_json::Map<String, JsonValue> = match serde_json::from_str(&row_pks_json)
        {
            Ok(m) => m,
            Err(_) => continue,
        };

        // Defense-in-depth: refuse to propagate unless row_pks names exactly
        // the target table's PK columns. A composite PK with only some keys
        // present would build a partial WHERE and over-DELETE every row
        // matching the partial key.
        let schema = match get_table_schema(tx, &target_table) {
            Ok(schema) => schema,
            Err(_) if merged_into.is_some() && can_merge => {
                pending_merges.insert(id.clone());
                continue;
            }
            Err(error) => return Err(DatabaseError::from(error).into()),
        };
        if !schema.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN)
            || !schema.iter().any(|c| c.name == COLUMN_HLCS_COLUMN)
        {
            if merged_into.is_some() && can_merge {
                pending_merges.insert(id.clone());
            }
            continue;
        }
        let expected_pks: HashSet<&str> = schema
            .iter()
            .filter(|c| c.is_pk)
            .map(|c| c.name.as_str())
            .collect();
        let provided_pks: HashSet<&str> = row_pks.keys().map(|k| k.as_str()).collect();
        if expected_pks.is_empty() || expected_pks != provided_pks {
            continue;
        }

        let (where_clause, values) = match build_pk_where_from_map(&row_pks) {
            Some(parts) => parts,
            None => continue,
        };
        // Same conversion the write path bound the row's PKs with, so a
        // BLOB key (`{"$blob_hex":…}`) matches the stored BLOB. A malformed
        // tag makes the entry malformed: skip it.
        let sql_params = match ValueConverter::convert_params(&values) {
            Ok(params) => params,
            Err(_) => continue,
        };
        let param_refs: Vec<&dyn rusqlite::ToSql> = sql_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();

        // The row's key as the scanner spells it, for its resend entries.
        let row_key = row_key_json(
            schema
                .iter()
                .filter(|c| c.is_pk)
                .filter_map(|c| Some((c.name.as_str(), row_pks.get(&c.name)?))),
        )?;

        // Resurrection check: keep the row if a column it ships was written
        // after the delete, and queue it to ship again (see `resurrect`). An
        // absent row needs no DELETE.
        let Some((row_hlc, column_hlcs)) =
            fetch_existing_hlcs(tx, &target_table, &where_clause, &values)?
        else {
            continue;
        };
        let columns = shipped_columns(&schema);
        let shipped = shipped_hlcs(&columns, &row_hlc, &column_hlcs);
        let newest = newest_shipped_hlc(&shipped, &row_hlc);
        if !should_propagate_delete(&delete_hlc, newest) {
            report.skipped_delete_target_newer += 1;
            let resend_columns = columns_to_resend(&columns, &shipped, &delete_hlc);
            if !resend_columns.is_empty() {
                // One delivery HLC for the rows this apply keeps, newer than
                // each delete they were kept against, so a replay does not
                // queue them again (see `queue_kept_against`).
                let stale = delivery
                    .as_deref()
                    .is_none_or(|hlc| !hlc_is_newer(hlc, &delete_hlc));
                if stale {
                    hlc_service
                        .advance_past_remote(&delete_hlc)
                        .map_err(DatabaseError::from)?;
                    *delivery = Some(
                        hlc_service
                            .new_timestamp_and_persist(tx)
                            .map_err(DatabaseError::from)?
                            .to_string(),
                    );
                }
                let delivered_at = delivery.as_deref().unwrap_or_default();
                for column in resend_columns {
                    resend::queue_kept_against(
                        tx,
                        &target_table,
                        &row_key,
                        column,
                        delivered_at,
                        Some(&delete_hlc),
                    )?;
                }
            }
            continue;
        }

        if let Some(survivor) = merged_into.filter(|_| can_merge) {
            let entry = serde_json::json!({ "id": id }).to_string();
            merges.set_origin(DELETED_ROWS_TABLE, &entry, true);
            let merged = merges.merge_on_delete(tx, &target_table, &row_pks, &survivor);
            let Some(merged) = merges.guard(merged)? else {
                break;
            };
            match merged {
                MergeOnDeleteOutcome::Merged => {
                    report.merged += 1;
                    continue;
                }
                MergeOnDeleteOutcome::Pending => {
                    pending_merges.insert(id.clone());
                    continue;
                }
                MergeOnDeleteOutcome::NotMerged => {}
            }
        }

        let delete_sql = format!("DELETE FROM \"{target_table}\" WHERE {where_clause}");
        tx.execute(&delete_sql, param_refs.as_slice())?;
        // The triggers are off, so the row's resend entries go here.
        resend::remove_row(tx, &target_table, &row_key)?;
    }
    Ok(pending_merges)
}

/// The ids among `delete_ids` whose entry is a merge's delete, naming a
/// survivor in `merged_into`.
pub(super) fn merge_delete_ids(
    tx: &Transaction<'_>,
    delete_ids: &HashSet<String>,
) -> crate::error::Result<HashSet<String>> {
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT 1 FROM \"{DELETED_ROWS_TABLE}\" WHERE id = ?1 AND {MERGED_INTO_COLUMN} IS NOT NULL"
    ))?;
    let mut ids = HashSet::new();
    for id in delete_ids {
        if stmt.exists([id])? {
            ids.insert(id.clone());
        }
    }
    Ok(ids)
}

/// The rows `delete_ids` delete, each with the ids of its delete-log
/// entries. An entry that is gone or names no usable row is left out.
pub(super) fn collect_inbound_delete_targets(
    tx: &Transaction<'_>,
    delete_ids: &HashSet<String>,
) -> crate::error::Result<HashMap<(String, String), HashSet<String>>> {
    let mut targets: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for id in delete_ids {
        let target = tx.query_row(
            &format!("SELECT table_name, row_pks FROM \"{DELETED_ROWS_TABLE}\" WHERE id = ?1"),
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        );
        let (table_name, row_pks) = match target {
            Ok(target) => target,
            Err(rusqlite::Error::QueryReturnedNoRows) => continue,
            Err(error) => return Err(Error::Sqlite(error)),
        };
        if let Some(key) = canonical_row_key(&table_name, &row_pks) {
            targets.entry(key).or_default().insert(id.clone());
        }
    }
    Ok(targets)
}

/// The key of the stored row `row_pks` names in `table_name`, as the table
/// compares keys: two spellings a collation or a type affinity makes equal,
/// such as `"A"` and `"a"` under `COLLATE NOCASE`, name one row and get one
/// identity. `None` when no row matches, the key names no row, or the
/// lookup fails; a caller then keeps the order that needs no identity.
pub(super) fn stored_row_identity(
    tx: &Transaction<'_>,
    table_name: &str,
    row_pks: &str,
) -> Option<(String, String)> {
    if !is_safe_identifier(table_name) {
        return None;
    }
    let row_pks = serde_json::from_str::<serde_json::Map<String, JsonValue>>(row_pks).ok()?;
    let (where_clause, values) = build_pk_where_from_map(&row_pks)?;
    let key = row_pks
        .keys()
        .map(|column| format!("quote(\"{column}\")"))
        .collect::<Vec<_>>()
        .join(" || ',' || ");
    let sql_params = ValueConverter::convert_params(&values).ok()?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = sql_params
        .iter()
        .map(|v| v as &dyn rusqlite::ToSql)
        .collect();
    let stored = tx
        .query_row(
            &format!("SELECT {key} FROM \"{table_name}\" WHERE {where_clause}"),
            param_refs.as_slice(),
            |row| row.get::<_, String>(0),
        )
        .ok()?;
    Some((table_name.to_string(), stored))
}

pub(crate) fn canonical_row_key(table_name: &str, row_pks: &str) -> Option<(String, String)> {
    let mut row_pks = serde_json::from_str::<serde_json::Map<String, JsonValue>>(row_pks).ok()?;
    for value in row_pks.values_mut() {
        *value = canonicalize_json(value);
    }
    Some((
        table_name.to_string(),
        serde_json::to_string(&row_pks).ok()?,
    ))
}

/// Delete-log rows arrive as ordinary column changes into
/// [`DELETED_ROWS_TABLE`]; collect their `id`s after admission and writing.
/// Admitted replays that lost LWW still propagate the stored tombstone, but
/// changes rejected by the policy or core must not cause a target DELETE.
pub(super) fn collect_inbound_delete_log_ids<'a>(
    changes: impl IntoIterator<Item = (usize, &'a ColumnChange)>,
    outcome: &ApplyOutcome,
) -> HashSet<String> {
    let rejected = outcome.refused_indices();
    let mut ids: HashSet<String> = HashSet::new();
    for (input_index, change) in changes {
        if change.table_name != DELETED_ROWS_TABLE || rejected.contains(&input_index) {
            continue;
        }
        if let Ok(map) = serde_json::from_str::<serde_json::Map<String, JsonValue>>(&change.row_pks)
        {
            if let Some(JsonValue::String(id)) = map.get("id") {
                ids.insert(id.clone());
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests;
