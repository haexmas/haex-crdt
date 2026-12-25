//! Signs what the migrations of an open stamped. They run before the
//! consumer's bootstrap hook, which may load the signing key, so they store a
//! mark in place of each signature and record it in the transaction that
//! wrote it. The mark stays with its value when a later migration renames the
//! table. An open that ends before the values are signed leaves the record
//! for the next one.

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{
    batch_rows, key_order, partition_columns, read_rows, set_config, sign_table, RowToSign, Values,
};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN};
use crate::crdt::hlc::HlcService;
use crate::crdt::sign::UNSIGNED_MARK_PREFIX;
use crate::crdt::trigger::{
    get_table_schema, has_misplaced_triggers, has_no_crdt_triggers, is_safe_identifier,
};
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::Result;
use crate::signature::SignatureProvider;
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Records that values carry `mark` in place of a signature. The mark is the
/// config key.
pub(in crate::database) fn record_unsigned(tx: &Transaction<'_>, mark: &str) -> Result<()> {
    set_config(tx, mark, "pending")
}

/// Signs every value that carries a recorded mark, each table in a
/// transaction of its own, and then removes the record. Returns the number of
/// values signed.
pub(in crate::database) fn sign_left_unsigned(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    let mut signed = 0;
    for mark in recorded_marks(conn).map_err(DatabaseError::from)? {
        for table in discover_crdt_tables(conn)? {
            if !carries(conn, &table, &mark)? {
                continue;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(DatabaseError::from)?;
            signed += sign_table(&tx, &table, hlc, provider, Values::Marked(&mark))?;
            tx.commit().map_err(DatabaseError::from)?;
        }
        conn.execute(
            &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1"),
            [&mark],
        )
        .map_err(DatabaseError::from)?;
    }
    Ok(signed)
}

fn recorded_marks(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare(&format!(
        "SELECT key FROM {TABLE_CRDT_CONFIGS} \
         WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key"
    ))?
    .query_map([UNSIGNED_MARK_PREFIX], |row| row.get(0))?
    .collect()
}

/// Whether a row of `table` may hold a value with `mark`.
fn carries(conn: &Connection, table: &str, mark: &str) -> Result<bool> {
    if !stores_signatures(conn, table)? {
        return Ok(false);
    }
    Ok(conn
        .query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM \"{table}\" \
                 WHERE instr(\"{COLUMN_SIGS_COLUMN}\", ?1))"
            ),
            [mark],
            |row| row.get(0),
        )
        .map_err(DatabaseError::from)?)
}

fn stores_signatures(conn: &Connection, table: &str) -> Result<bool> {
    let schema = get_table_schema(conn, table).map_err(DatabaseError::from)?;
    let has = |name: &str| schema.iter().any(|column| column.name == name);
    Ok(is_safe_identifier(table) && has(COLUMN_HLCS_COLUMN) && has(COLUMN_SIGS_COLUMN))
}

/// `rows` with only the columns that carry `mark`. A value without any
/// signature is not one of them: an apply policy may have kept it that way,
/// and signing it here would vouch for it.
pub(super) fn marked(rows: Vec<RowToSign>, mark: &str) -> Vec<RowToSign> {
    rows.into_iter()
        .map(|mut row| {
            let sigs = &row.sigs;
            row.columns.retain(|(column, _, _)| {
                sigs.get(column)
                    .is_some_and(|sig| sig.as_str() == Some(mark))
            });
            row
        })
        .collect()
}

/// Checks that a signature can cover every value of a table without triggers
/// of its own: nothing checked its values when a migration wrote them, and
/// the open signs the table as a whole (see [`super::sign_renamed_tables`]).
/// It would fail there every time.
pub(in crate::database) fn check_signable(tx: &Transaction<'_>, table: &str) -> Result<()> {
    let own_triggers = !has_misplaced_triggers(tx, table).map_err(DatabaseError::from)?
        && !has_no_crdt_triggers(tx, table).map_err(DatabaseError::from)?;
    if own_triggers || !stores_signatures(tx, table)? {
        return Ok(());
    }
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let (schema_keys, data) = partition_columns(&schema);
    let keys = key_order(tx, table)?;
    let mut after: Option<Vec<_>> = None;
    loop {
        let (rows, last) = read_rows(
            tx,
            table,
            &keys,
            &schema_keys,
            &data,
            after.as_deref(),
            batch_rows(),
            false,
        )?;
        if rows.len() < batch_rows() {
            return Ok(());
        }
        after = last;
    }
}
