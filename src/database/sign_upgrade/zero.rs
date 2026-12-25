//! Renews signatures over negative zero, once per store (spec 014). Part of
//! [`super`].
//!
//! Zero has one form, without a sign, in every value and row key that is
//! signed or shipped. A store written before that can hold signatures over
//! the other one, which no longer verify.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{
    config_value, discover_crdt_tables, get_table_schema, is_safe_identifier, partition_columns,
    set_config, sign_changes, sign_table, DatabaseError, HlcService, Result, SignatureProvider,
    Values,
};
use crate::crdt::apply::{canonical_row_key, canonicalize_json};
use crate::crdt::hold::store;

/// Config key set to `complete` once the pass has finished.
const CONFIG_KEY: &str = "negative_zero_signatures";

/// Signs again, under their HLC, the values of every table that holds a
/// negative zero whose signature no longer verifies, and queues them for
/// resend; the same for the changes of held groups. Returns how many values
/// it signed.
pub(in crate::database) fn renew_negative_zero(
    conn: &mut Connection,
    hlc: &HlcService,
    provider: &dyn SignatureProvider,
) -> Result<usize> {
    if config_value(conn, CONFIG_KEY)?.as_deref() == Some("complete") {
        return Ok(0);
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DatabaseError::from)?;
    let mut signed = 0;
    for table in discover_crdt_tables(&tx)? {
        if is_safe_identifier(&table) && holds_negative_zero(&tx, &table)? {
            signed += sign_table(&tx, &table, hlc, provider, Values::Rejected)?;
        }
    }
    renew_held(&tx, provider)?;
    set_config(&tx, CONFIG_KEY, "complete")?;
    tx.commit().map_err(DatabaseError::from)?;
    Ok(signed)
}

/// Whether a key or shipped column of `table` holds a negative zero. SQL
/// cannot tell it from zero, so the sign is read here.
fn holds_negative_zero(tx: &Transaction<'_>, table: &str) -> Result<bool> {
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let (keys, data) = partition_columns(&schema);
    for column in keys.into_iter().chain(data) {
        let name = column.name.replace('"', "\"\"");
        let mut statement = tx
            .prepare(&format!(
                "SELECT \"{name}\" FROM \"{table}\" \
                 WHERE typeof(\"{name}\") = 'real' AND \"{name}\" = 0"
            ))
            .map_err(DatabaseError::from)?;
        let mut rows = statement.query([]).map_err(DatabaseError::from)?;
        while let Some(row) = rows.next().map_err(DatabaseError::from)? {
            let value = row.get_ref(0).map_err(DatabaseError::from)?;
            if matches!(value, ValueRef::Real(f) if f.is_sign_negative()) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Gives the held changes with a negative zero its one form and signs them.
fn renew_held(tx: &Transaction<'_>, provider: &dyn SignatureProvider) -> Result<()> {
    for group in store::all(tx)? {
        let mut renewed = Vec::new();
        let mut changes = group.changes;
        for (at, change) in changes.iter_mut().enumerate() {
            let value = canonicalize_json(&change.value);
            let row_key = canonical_row_key(&change.table_name, &change.row_pks)
                .map_or_else(|| change.row_pks.clone(), |(_, row_key)| row_key);
            // As numbers the two zeros are equal; their text differs.
            let texts = [&value, &change.value].map(ToString::to_string);
            if texts[0] != texts[1] || row_key != change.row_pks {
                change.value = value;
                change.row_pks = row_key;
                renewed.push(at);
            }
        }
        if renewed.is_empty() {
            continue;
        }
        let to_sign: Vec<_> = renewed.iter().map(|&at| changes[at].clone()).collect();
        for (at, change) in renewed
            .into_iter()
            .zip(sign_changes(to_sign, group.id, provider)?)
        {
            changes[at] = change;
        }
        store::rewrite_changes(tx, group.id, &changes)?;
    }
    Ok(())
}
