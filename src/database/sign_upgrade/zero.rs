//! Renews signatures over negative zero, once per store (spec 014). Part of
//! [`super`].
//!
//! Zero has one form, without a sign, in every value and row key that is
//! signed or shipped. A store written before that can hold signatures over
//! the other one, which no longer verify. Only a value whose signature is valid
//! for that spelling is signed again: any other stays as untrusted as it is.

use std::fmt;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value as JsonValue;

use super::rows::RowToSign;
use super::{
    config_value, discover_crdt_tables, get_table_schema, is_safe_identifier, partition_columns,
    set_config, sign_changes, sign_table, DatabaseError, HlcService, Result, SignatureProvider,
    Values,
};
use crate::crdt::apply::{canonicalize_json, spelled_sig_preimage};
use crate::crdt::hold::store;
use crate::crdt::scanner::row_key::row_key_json;
use crate::crdt::scanner::ColumnChange;
use crate::signature::Verdict;

/// Config key set to `complete` once the pass has finished.
const CONFIG_KEY: &str = "negative_zero_signatures";
/// Zeros of one key whose signs are tried in every combination.
const MAX_KEY_ZEROS: usize = 8;

/// Signs again, under their HLC, the values an earlier version signed with a
/// negative zero in them or in their row's key, and queues them for resend;
/// the same for the changes of held groups. Returns how many values it
/// signed.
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
            signed += sign_table(&tx, &table, hlc, provider, Values::NegativeZero)?;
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

/// `rows` with only the columns whose stored signature is valid with a
/// negative zero in the value or the key.
pub(super) fn signed_with_sign(
    table: &str,
    provider: &dyn SignatureProvider,
    mut rows: Vec<RowToSign>,
) -> Result<Vec<RowToSign>> {
    for row in &mut rows {
        let keys = key_spellings(&row.row_key)?;
        let sigs = &row.sigs;
        row.columns.retain(|(column, hlc, value)| {
            let Some(sig) = sigs.get(column) else {
                return false;
            };
            let mut values = vec![value.to_string()];
            if is_zero(value) {
                values.push(JsonValue::from(-0.0).to_string());
            }
            // The first of each is the one without a sign.
            let spellings = keys.iter().enumerate().flat_map(|(k, key)| {
                let values = values.iter().enumerate();
                values.filter_map(move |(v, value)| (k + v > 0).then_some((key, value)))
            });
            spellings.into_iter().any(|(key, value)| {
                let preimage = spelled_sig_preimage(table, key, column, hlc, value);
                provider.verify_column(&preimage, sig) == Verdict::Valid
            })
        });
    }
    Ok(rows)
}

/// `row_key` with each combination of signs its zeros can have; the first is
/// the one without any.
fn key_spellings(row_key: &str) -> Result<Vec<String>> {
    let pairs = key_parts(row_key)?;
    let zeros: Vec<usize> = (0..pairs.len())
        .filter(|at| is_zero(&pairs[*at].1))
        .take(MAX_KEY_ZEROS)
        .collect();
    let mut spellings = Vec::with_capacity(1 << zeros.len());
    for signs in 0..1_usize << zeros.len() {
        let mut pairs = pairs.clone();
        for (bit, at) in zeros.iter().enumerate() {
            if signs >> bit & 1 == 1 {
                pairs[*at].1 = JsonValue::from(-0.0);
            }
        }
        spellings.push(join_key(&pairs)?);
    }
    Ok(spellings)
}

fn is_zero(value: &JsonValue) -> bool {
    value.is_f64() && value.as_f64() == Some(0.0)
}

fn has_negative_zero(value: &JsonValue) -> bool {
    match value {
        JsonValue::Array(values) => values.iter().any(has_negative_zero),
        JsonValue::Object(object) => object.values().any(has_negative_zero),
        _ => is_zero(value) && value.as_f64().is_some_and(f64::is_sign_negative),
    }
}

/// Gives the held changes signed with a negative zero its one form and signs
/// them.
fn renew_held(tx: &Transaction<'_>, provider: &dyn SignatureProvider) -> Result<()> {
    for group in store::all(tx)? {
        let mut changes = group.changes;
        let mut renewed = Vec::new();
        for (at, change) in changes.iter_mut().enumerate() {
            if let Some((row_key, value)) = without_sign(change, provider)? {
                change.row_pks = row_key;
                change.value = value;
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

/// The row key and value of `change` without the sign of a zero, if one has
/// it and the signature is valid for the change as it is.
fn without_sign(
    change: &ColumnChange,
    provider: &dyn SignatureProvider,
) -> Result<Option<(String, JsonValue)>> {
    // A key that does not parse is for the retry to refuse.
    let Ok(mut key) = key_parts(&change.row_pks) else {
        return Ok(None);
    };
    let signed = has_negative_zero(&change.value) || key.iter().any(|(_, v)| has_negative_zero(v));
    let Some(sig) = change.sig.as_ref().filter(|_| signed) else {
        return Ok(None);
    };
    let preimage = spelled_sig_preimage(
        &change.table_name,
        &change.row_pks,
        &change.column_name,
        &change.hlc_timestamp,
        &change.value.to_string(),
    );
    if provider.verify_column(&preimage, sig) != Verdict::Valid {
        return Ok(None);
    }
    for (_, value) in &mut key {
        *value = canonicalize_json(value);
    }
    Ok(Some((join_key(&key)?, canonicalize_json(&change.value))))
}

fn join_key(pairs: &[(String, JsonValue)]) -> Result<String> {
    Ok(row_key_json(
        pairs.iter().map(|(name, v)| (name.as_str(), v)),
    )?)
}

/// The parts of a row key in the order it spells them, which its signatures
/// cover and `serde_json::Map` does not keep.
fn key_parts(row_key: &str) -> Result<Vec<(String, JsonValue)>> {
    let KeyParts(pairs) =
        serde_json::from_str(row_key).map_err(|source| DatabaseError::SerializationError {
            context: "a row key".to_string(),
            source,
        })?;
    Ok(pairs)
}

struct KeyParts(Vec<(String, JsonValue)>);

impl<'de> Deserialize<'de> for KeyParts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Parts;
        impl<'de> Visitor<'de> for Parts {
            type Value = KeyParts;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<KeyParts, A::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    pairs.push(pair);
                }
                Ok(KeyParts(pairs))
            }
        }
        deserializer.deserialize_map(Parts)
    }
}
