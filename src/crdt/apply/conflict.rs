//! Conflicts: the values a clear of a `UNIQUE` collision displaced (spec
//! 011, US3).
//!
//! A conflict is a row of [`CONFLICTS_TABLE`], a synced table the crate
//! owns. It is keyed by the displaced claim (table, index, the losing row's
//! key, the claim's HLC), so every store that detects the same collision
//! writes the same row, and the stores end with one (research R5).
//! Detection writes and stamps only `winner_pks` and `displaced`, never
//! `resolved`: a late detection can never reopen a resolved conflict.
//!
//! The conflict is written under the clear's stamp and delivery HLC, so the
//! scanner and the hold machinery keep the two in one group (research R6).

use std::collections::HashSet;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::Transaction;
use serde_json::{json, Map, Value as JsonValue};
use sha2::{Digest, Sha256};

use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::columns::{CONFLICTS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::row_key::row_key_json;
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// The key columns of [`CONFLICTS_TABLE`], in schema order.
const KEY_COLUMNS: [&str; 5] = [
    "table_name",
    "index_name",
    "loser_pks",
    "claim_hlc",
    "claim_digest",
];

/// What names one conflict: the displaced claim.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConflictKey {
    /// The table of the collision, the owner of the conflict.
    pub table_name: String,
    /// The `UNIQUE` index the claims collided on.
    pub index_name: String,
    /// Canonical row key (a JSON object) of the row whose claim was cleared.
    pub loser_pks: String,
    /// HLC of the displaced claim: the newest HLC among its cells.
    pub claim_hlc: String,
    /// SHA-256 digest of the displaced cells, distinguishing different
    /// snapshots that share the same newest cell HLC.
    pub claim_digest: String,
}

/// An open conflict, as [`crate::Database::conflicts`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub key: ConflictKey,
    /// Canonical row key of the row that kept the value.
    pub winner_pks: String,
    /// The cleared cells, by column name.
    pub displaced: Vec<DisplacedValue>,
}

/// One cleared cell of a conflict, as it was before the clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplacedValue {
    pub column: String,
    /// The value, spelled as the crate spells values on the wire (a BLOB as
    /// `{"$blob_hex": ...}`).
    pub value: JsonValue,
    /// The HLC the cell carried.
    pub hlc: String,
    /// The signature the cell carried.
    pub signature: Option<JsonValue>,
}

/// A conflict that became open on this store during an apply call or a
/// retry, recorded here or received from another store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedConflict {
    pub key: ConflictKey,
}

/// A claim a clear displaced on one index.
pub(super) struct DisplacedClaim {
    pub index_name: String,
    /// The newest HLC among the claim's cells.
    pub claim_hlc: String,
    /// Canonical row key of the row that kept the value.
    pub winner_pks: String,
    /// The cleared cells, as they were before the clear.
    pub cells: Vec<DisplacedCell>,
}

/// One cell of a claim: its value, and the HLC and signature it carried.
pub(super) struct DisplacedCell {
    pub column: String,
    pub value: SqlValue,
    pub hlc: Option<String>,
    pub sig: Option<JsonValue>,
}

/// Writes one conflict per claim in `displaced`, which the clear of row
/// `loser_pks` of `table_name` under `stamp` displaced, as a write of this
/// store signed with `signer`. A conflict new on this store goes to
/// `opened`.
pub(super) fn record_conflicts(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    table_name: &str,
    loser_pks: &str,
    stamp: &LocalStamp,
    displaced: Vec<DisplacedClaim>,
    opened: &mut Vec<OpenedConflict>,
) -> Result<()> {
    for claim in displaced {
        let displaced = displaced_json(&claim.cells)?;
        let claim_digest = displaced_digest(&displaced);
        let key = [
            table_name,
            &claim.index_name,
            loser_pks,
            &claim.claim_hlc,
            &claim_digest,
        ]
        .map(|value| JsonValue::String(value.to_string()));
        let inserted = tx.execute(
            &format!(
                "INSERT OR IGNORE INTO {CONFLICTS_TABLE} \
                 (table_name, index_name, loser_pks, claim_hlc, claim_digest, winner_pks, displaced) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
            ),
            (
                table_name,
                &claim.index_name,
                loser_pks,
                &claim.claim_hlc,
                &claim_digest,
                &claim.winner_pks,
                &displaced,
            ),
        )?;
        if inserted == 1 {
            opened.push(OpenedConflict {
                key: ConflictKey {
                    table_name: table_name.to_string(),
                    index_name: claim.index_name.clone(),
                    loser_pks: loser_pks.to_string(),
                    claim_hlc: claim.claim_hlc.clone(),
                    claim_digest: claim_digest.clone(),
                },
            });
        }
        let key_map: Map<String, JsonValue> = KEY_COLUMNS
            .iter()
            .map(|column| column.to_string())
            .zip(key.iter().cloned())
            .collect();
        let (where_clause, pk_values) =
            build_pk_where_from_map(&key_map).ok_or_else(|| DatabaseError::ValidationError {
                reason: format!("unusable conflict key for '{table_name}'"),
            })?;
        let row_hlc: String = tx.query_row(
            &format!(
                "SELECT COALESCE({HLC_TIMESTAMP_COLUMN}, '') FROM {CONFLICTS_TABLE} \
                 WHERE table_name = ?1 AND index_name = ?2 AND loser_pks = ?3 AND claim_hlc = ?4 \
                 AND claim_digest = ?5"
            ),
            (
                table_name,
                &claim.index_name,
                loser_pks,
                &claim.claim_hlc,
                &claim_digest,
            ),
            |row| row.get(0),
        )?;
        let row_key = row_key_json(KEY_COLUMNS.into_iter().zip(key.iter()))?;
        let row = LocalRow {
            table_name: CONFLICTS_TABLE,
            row_key: &row_key,
            where_clause: &where_clause,
            pk_values: &pk_values,
            row_hlc: &row_hlc,
            has_sigs_column: true,
        };
        let cells = [
            ("winner_pks".to_string(), SqlValue::Text(claim.winner_pks)),
            ("displaced".to_string(), SqlValue::Text(displaced)),
        ];
        write_local_cells(tx, signer, &row, &cells, stamp)?;
    }
    restamp_conflicts_for_loser(tx, signer, table_name, loser_pks, stamp)
}

/// A later clear of the same row can replace the earlier clear before a
/// scan. Re-stamp every conflict for the row under the latest clear so a
/// full scan and a resend scan both keep the pair in one delivery group.
fn restamp_conflicts_for_loser(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    table_name: &str,
    loser_pks: &str,
    stamp: &LocalStamp,
) -> Result<()> {
    let rows = {
        let mut stmt = tx.prepare(&format!(
            "SELECT index_name, claim_hlc, claim_digest, winner_pks, displaced, \
             COALESCE({HLC_TIMESTAMP_COLUMN}, '') FROM {CONFLICTS_TABLE} \
             WHERE table_name = ?1 AND loser_pks = ?2"
        ))?;
        let rows = stmt
            .query_map((table_name, loser_pks), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (index_name, claim_hlc, claim_digest, winner_pks, displaced, row_hlc) in rows {
        let values = [
            table_name,
            &index_name,
            loser_pks,
            &claim_hlc,
            &claim_digest,
        ]
        .map(|value| JsonValue::String(value.to_string()));
        let key_map: Map<String, JsonValue> = KEY_COLUMNS
            .iter()
            .map(|column| column.to_string())
            .zip(values.iter().cloned())
            .collect();
        let (where_clause, pk_values) =
            build_pk_where_from_map(&key_map).ok_or_else(|| DatabaseError::ValidationError {
                reason: format!("unusable conflict key for '{table_name}'"),
            })?;
        let row_key = row_key_json(KEY_COLUMNS.into_iter().zip(values.iter()))?;
        let row = LocalRow {
            table_name: CONFLICTS_TABLE,
            row_key: &row_key,
            where_clause: &where_clause,
            pk_values: &pk_values,
            row_hlc: &row_hlc,
            has_sigs_column: true,
        };
        let cells = [
            ("winner_pks".to_string(), SqlValue::Text(winner_pks)),
            ("displaced".to_string(), SqlValue::Text(displaced)),
        ];
        write_local_cells(tx, signer, &row, &cells, stamp)?;
    }
    Ok(())
}

/// Reads back a `displaced` column [`displaced_json`] wrote.
pub(crate) fn parse_displaced(text: &str) -> Result<Vec<DisplacedValue>> {
    let cells: Map<String, JsonValue> =
        serde_json::from_str(text).map_err(|source| DatabaseError::SerializationError {
            context: format!("displaced cells of a row in '{CONFLICTS_TABLE}'"),
            source,
        })?;
    Ok(cells
        .into_iter()
        .map(|(column, mut cell)| DisplacedValue {
            column,
            value: cell
                .get_mut("value")
                .map(JsonValue::take)
                .unwrap_or_default(),
            hlc: cell["hlc"].as_str().unwrap_or_default().to_string(),
            signature: cell
                .get("sig")
                .filter(|signature| !signature.is_null())
                .cloned(),
        })
        .collect())
}

/// The `displaced` column: column name → `{value, hlc, sig}`, the value
/// spelled as the crate spells it on the wire. Keys are sorted, so every
/// store writes the same text.
fn displaced_json(cells: &[DisplacedCell]) -> Result<String> {
    let mut map = Map::new();
    for cell in cells {
        let value = convert_value_ref_to_json(ValueRef::from(&cell.value))?;
        map.insert(
            cell.column.clone(),
            json!({ "value": value, "hlc": cell.hlc, "sig": cell.sig }),
        );
    }
    Ok(JsonValue::Object(map).to_string())
}

pub(super) fn displaced_digest(displaced: &str) -> String {
    format!("{:x}", Sha256::digest(displaced.as_bytes()))
}

/// The conflict a remote write inserts into `table_name` at `row_pks`: one
/// received from another store. `None` for any other write.
pub(super) fn received(
    table_name: &str,
    exists: bool,
    row_pks: &Map<String, JsonValue>,
) -> Option<OpenedConflict> {
    if table_name != CONFLICTS_TABLE || exists {
        return None;
    }
    let text = |column: &str| row_pks.get(column)?.as_str().map(str::to_string);
    Some(OpenedConflict {
        key: ConflictKey {
            table_name: text("table_name")?,
            index_name: text("index_name")?,
            loser_pks: text("loser_pks")?,
            claim_hlc: text("claim_hlc")?,
            claim_digest: text("claim_digest")?,
        },
    })
}

/// Keeps each conflict of `opened` once, and only if it is still open at
/// the end of the call.
pub(super) fn keep_open(tx: &Transaction<'_>, opened: &mut Vec<OpenedConflict>) -> Result<()> {
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for conflict in opened.drain(..) {
        if !seen.insert(conflict.key.clone()) {
            continue;
        }
        let key = &conflict.key;
        let open: bool = tx.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {CONFLICTS_TABLE} WHERE table_name = ?1 \
                 AND index_name = ?2 AND loser_pks = ?3 AND claim_hlc = ?4 \
                 AND claim_digest = ?5 AND resolved IS NULL)"
            ),
            (
                &key.table_name,
                &key.index_name,
                &key.loser_pks,
                &key.claim_hlc,
                &key.claim_digest,
            ),
            |row| row.get(0),
        )?;
        if open {
            kept.push(conflict);
        }
    }
    *opened = kept;
    Ok(())
}
