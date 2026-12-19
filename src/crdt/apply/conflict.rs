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

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::Transaction;
use serde_json::{json, Map, Value as JsonValue};

use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::local_write::{write_local_cells, LocalRow, LocalStamp};
use crate::crdt::columns::{CONFLICTS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::row_key::row_key_json;
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::signature::SignatureProvider;

/// The key columns of [`CONFLICTS_TABLE`], in schema order.
const KEY_COLUMNS: [&str; 4] = ["table_name", "index_name", "loser_pks", "claim_hlc"];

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
/// store signed with `signer`.
pub(super) fn record_conflicts(
    tx: &Transaction<'_>,
    signer: &dyn SignatureProvider,
    table_name: &str,
    loser_pks: &str,
    stamp: &LocalStamp,
    displaced: Vec<DisplacedClaim>,
) -> Result<()> {
    for claim in displaced {
        let key = [table_name, &claim.index_name, loser_pks, &claim.claim_hlc]
            .map(|value| JsonValue::String(value.to_string()));
        let displaced = displaced_json(&claim.cells)?;
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO {CONFLICTS_TABLE} \
                 (table_name, index_name, loser_pks, claim_hlc, winner_pks, displaced) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
            ),
            (
                table_name,
                &claim.index_name,
                loser_pks,
                &claim.claim_hlc,
                &claim.winner_pks,
                &displaced,
            ),
        )?;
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
                 WHERE table_name = ?1 AND index_name = ?2 AND loser_pks = ?3 AND claim_hlc = ?4"
            ),
            (table_name, &claim.index_name, loser_pks, &claim.claim_hlc),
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
    Ok(())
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
