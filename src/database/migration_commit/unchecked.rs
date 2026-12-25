//! The tables the migrations of an open changed and nothing has checked yet.
//! One migration may leave a table for a later one to finish, so they are
//! checked in the last pending one. They are recorded in the store: an open
//! that ends in between leaves them to the next one.

use std::collections::HashSet;

use rusqlite::Transaction;

use crate::crdt::trigger::check_synced_table;
use crate::database::schema::SyncedColumns;
use crate::database::sign_upgrade::{check_signable, set_config};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Prefix of the config key a changed table has.
const UNCHECKED_PREFIX: &str = "unchecked_table:";

/// Records that a migration changed `tables`.
pub(super) fn record(tx: &Transaction<'_>, tables: &HashSet<String>) -> Result<()> {
    for table in tables {
        set_config(tx, &format!("{UNCHECKED_PREFIX}{table}"), "pending")?;
    }
    Ok(())
}

/// Checks the recorded tables that are still synced: against the rules of
/// synced tables, and that a signature can cover their values. Then removes
/// the records.
pub(super) fn check_recorded(tx: &Transaction<'_>, current: &SyncedColumns) -> Result<()> {
    for table in recorded(tx).map_err(DatabaseError::from)? {
        if current.contains_key(&table) {
            check_synced_table(tx, &table).map_err(DatabaseError::from)?;
            check_signable(tx, &table)?;
        }
    }
    tx.execute(
        &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE substr(key, 1, length(?1)) = ?1"),
        [UNCHECKED_PREFIX],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}

fn recorded(tx: &Transaction<'_>) -> rusqlite::Result<Vec<String>> {
    tx.prepare(&format!(
        "SELECT substr(key, length(?1) + 1) FROM {TABLE_CRDT_CONFIGS} \
         WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key"
    ))?
    .query_map([UNCHECKED_PREFIX], |row| row.get(0))?
    .collect()
}
