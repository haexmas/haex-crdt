//! Signs what the migrations of an open stamped. They run before the
//! consumer's bootstrap hook, which may load the signing key, so they leave
//! those values unsigned and record the tables in the transaction that wrote
//! them. An open that ends before they are signed leaves the record for the
//! next one.

use std::collections::BTreeSet;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{set_config, sign_table, RowToSign, Values};
use crate::crdt::hlc::HlcService;
use crate::crdt::sign::SIGNATURE_TO_COME;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::SignatureProvider;
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Prefix of the config key a table with unsigned values has.
const UNSIGNED_PREFIX: &str = "unsigned_table:";

/// Records that `tables` hold values marked with [`SIGNATURE_TO_COME`].
pub(in crate::database) fn record_unsigned(
    tx: &Transaction<'_>,
    tables: &BTreeSet<String>,
) -> Result<()> {
    for table in tables {
        set_config(tx, &format!("{UNSIGNED_PREFIX}{table}"), "pending")?;
    }
    Ok(())
}

/// Signs the values marked with [`SIGNATURE_TO_COME`] in every recorded table, each table
/// in a transaction of its own that also removes its record. A table that is
/// gone was dropped, or renamed and signed as a whole under its new name.
/// Returns the number of values signed.
pub(in crate::database) fn sign_left_unsigned(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    let recorded = recorded_tables(conn).map_err(DatabaseError::from)?;
    if recorded.is_empty() {
        return Ok(0);
    }
    let synced = discover_crdt_tables(conn)?;
    let mut signed = 0;
    for table in recorded {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DatabaseError::from)?;
        if synced.contains(&table) {
            signed += sign_table(&tx, &table, hlc, provider, Values::ToCome)?;
        }
        tx.execute(
            &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
            [format!("{UNSIGNED_PREFIX}{table}")],
        )
        .map_err(DatabaseError::from)?;
        tx.commit().map_err(DatabaseError::from)?;
    }
    Ok(signed)
}

fn recorded_tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare(&format!(
        "SELECT substr(key, length(?1) + 1) FROM {TABLE_CRDT_CONFIGS} \
         WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key"
    ))?
    .query_map([UNSIGNED_PREFIX], |row| row.get(0))?
    .collect()
}

/// `rows` with only the columns a migration of an open left unsigned. A
/// value without any signature is not one of them: an apply policy may have
/// kept it that way, and signing it here would vouch for it.
pub(super) fn left_unsigned(rows: Vec<RowToSign>) -> Vec<RowToSign> {
    rows.into_iter()
        .map(|mut row| {
            let sigs = &row.sigs;
            row.columns.retain(|(column, _, _)| {
                sigs.get(column)
                    .is_some_and(|sig| sig.as_str() == Some(SIGNATURE_TO_COME))
            });
            row
        })
        .collect()
}
