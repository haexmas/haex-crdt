//! The conflict surface of [`Database`] (spec 011, US4): read and resolve
//! conflicts, always for the tables the caller names. Which tables a caller
//! may see is the consumer's call; the crate never returns or touches a
//! conflict of another table.

use rusqlite::types::Value as SqlValue;

use super::Database;
use crate::crdt::apply::conflict::parse_displaced;
use crate::crdt::apply::{Conflict, ConflictKey};
use crate::crdt::columns::{CONFLICTS_TABLE, HLC_FUNCTION_NAME};
use crate::db::error::DatabaseError;
use crate::error::Result;

impl Database {
    /// The open conflicts of `tables`, by table, index, losing row and claim
    /// identity. Empty `tables` returns an empty list. `tables` is the
    /// authorization boundary: callers must not reuse a name for a new owner
    /// while old conflict history under that name remains.
    pub fn conflicts(&self, tables: &[&str]) -> Result<Vec<Conflict>> {
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; tables.len()].join(", ");
        let sql = format!(
            "SELECT table_name, index_name, loser_pks, claim_hlc, claim_digest, winner_pks, displaced \
             FROM {CONFLICTS_TABLE} WHERE resolved IS NULL AND table_name IN ({placeholders}) \
             ORDER BY table_name, index_name, loser_pks, claim_hlc, claim_digest"
        );
        let params: Vec<SqlValue> = tables
            .iter()
            .map(|table| SqlValue::Text(table.to_string()))
            .collect();
        self.with_locked_conn(|conn| {
            let mut stmt = conn.prepare(&sql).map_err(DatabaseError::from)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |row| {
                    Ok((
                        ConflictKey {
                            table_name: row.get(0)?,
                            index_name: row.get(1)?,
                            loser_pks: row.get(2)?,
                            claim_hlc: row.get(3)?,
                            claim_digest: row.get(4)?,
                        },
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                })
                .map_err(DatabaseError::from)?;
            rows.map(|row| {
                let (key, winner_pks, displaced) = row.map_err(DatabaseError::from)?;
                Ok(Conflict {
                    key,
                    winner_pks,
                    displaced: parse_displaced(&displaced)?,
                })
            })
            .collect()
        })
    }

    /// Marks the conflict `key` resolved, as a write of this store that the
    /// next scan ships. Fails with [`DatabaseError::ConflictOutOfScope`] when
    /// `key.table_name` is not in `tables`, and changes nothing; an unknown
    /// or already resolved key is no error.
    pub fn resolve_conflict(&self, tables: &[&str], key: &ConflictKey) -> Result<()> {
        if !tables.contains(&key.table_name.as_str()) {
            return Err(DatabaseError::ConflictOutOfScope {
                table_name: key.table_name.clone(),
            }
            .into());
        }
        let sql = format!(
            "UPDATE {CONFLICTS_TABLE} SET resolved = {HLC_FUNCTION_NAME}() \
             WHERE table_name = ?1 AND index_name = ?2 AND loser_pks = ?3 AND claim_hlc = ?4 \
             AND claim_digest = ?5 AND resolved IS NULL"
        );
        self.write(|tx| {
            tx.execute(
                &sql,
                &[
                    &key.table_name,
                    &key.index_name,
                    &key.loser_pks,
                    &key.claim_hlc,
                    &key.claim_digest,
                ],
            )
        })?;
        Ok(())
    }
}
