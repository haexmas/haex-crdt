//! The columns a transaction stamped and has not signed yet.
//!
//! A transaction the crate opens signs in **deferred** mode: the triggers
//! record every column they stamp here, and the crate signs them together
//! before `COMMIT` ([`super::commit::sign_pending`]). Every other statement
//! signs in **immediate** mode, inside its trigger. The commit hook refuses
//! to commit while a column is still pending, so a path that forgets to
//! sign fails instead of committing unsigned values.
//!
//! Pending columns are kept per row, so a bulk write builds each row's
//! canonical key once, not once per column.

use std::collections::HashMap;

use rusqlite::types::{Value as SqlValue, ValueRef};

use crate::crdt::scanner::row_key::row_key_json;
use crate::db::core::convert_value_ref_to_json;
use crate::db::error::DatabaseError;

/// One stamped column: its table, the canonical key of its row and its
/// name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PendingColumn {
    pub table: String,
    pub row_key: String,
    pub column: String,
}

/// The pending columns of one row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PendingRow {
    pub table: String,
    pub row_key: String,
    /// The primary-key columns and values, in schema order, when the
    /// trigger passed them; otherwise read from `row_key` at commit.
    pub pk: Option<Vec<(String, SqlValue)>>,
    /// The HLC every pending column of the row was stamped with, when the
    /// trigger passed one and they agree; otherwise read from the row's
    /// HLC map at commit.
    pub hlc: Option<String>,
    /// Each pending column once, in the order first stamped.
    pub columns: Vec<String>,
}

impl PendingRow {
    fn add(&mut self, column: &str, hlc: Option<&str>) {
        if self.hlc.as_deref() != hlc {
            self.hlc = None;
        }
        if !self.columns.iter().any(|c| c == column) {
            self.columns.push(column.to_string());
        }
    }

    fn is_row(&self, table: &str, pk: &[(&str, ValueRef<'_>)]) -> bool {
        let Some(own) = &self.pk else {
            return false;
        };
        self.table == table
            && own.len() == pk.len()
            && own
                .iter()
                .zip(pk)
                .all(|((name, value), (other_name, other))| {
                    name == other_name && ValueRef::from(value) == *other
                })
    }
}

/// The signing mode of the current transaction and its pending columns.
#[derive(Debug, Default, Clone)]
pub(crate) struct SigningState {
    deferred: bool,
    rows: Vec<PendingRow>,
    /// `(table, row key)` to the row's index in `rows`.
    index: HashMap<(String, String), usize>,
}

impl SigningState {
    /// Switches the current transaction to deferred signing.
    pub fn defer(&mut self) {
        self.deferred = true;
    }

    pub fn is_deferred(&self) -> bool {
        self.deferred
    }

    /// Records a column a trigger stamped, with its HLC and the row's
    /// primary key. A column stamped twice in one transaction is pending
    /// once: the transaction has one HLC, and the crate signs the value the
    /// row holds at commit.
    pub fn record_stamp(
        &mut self,
        table: &str,
        column: &str,
        hlc: Option<&str>,
        pk: &[(&str, ValueRef<'_>)],
    ) -> Result<(), DatabaseError> {
        // A trigger stamps the columns of one row one after the other.
        if let Some(last) = self.rows.last_mut() {
            if last.is_row(table, pk) {
                last.add(column, hlc);
                return Ok(());
            }
        }
        let json: Vec<(&str, serde_json::Value)> = pk
            .iter()
            .map(|(name, value)| Ok((*name, convert_value_ref_to_json(*value)?)))
            .collect::<Result<_, DatabaseError>>()?;
        let row_key = row_key_json(json.iter().map(|(name, value)| (*name, value)))?;
        let pk = pk
            .iter()
            .map(|(name, value)| {
                let value = SqlValue::try_from(*value).map_err(|source| {
                    DatabaseError::ValidationError {
                        reason: format!("primary key '{name}' of a row in '{table}': {source}"),
                    }
                })?;
                Ok((name.to_string(), value))
            })
            .collect::<Result<_, DatabaseError>>()?;
        self.row_mut(table, row_key, Some(pk), hlc.map(str::to_string))
            .add(column, hlc);
        Ok(())
    }

    /// Records a stamped column by its row key alone; its HLC and primary
    /// key are read at commit.
    pub fn record(&mut self, column: PendingColumn) {
        self.row_mut(&column.table, column.row_key, None, None)
            .add(&column.column, None);
    }

    fn row_mut(
        &mut self,
        table: &str,
        row_key: String,
        pk: Option<Vec<(String, SqlValue)>>,
        hlc: Option<String>,
    ) -> &mut PendingRow {
        let next = self.rows.len();
        let at = *self
            .index
            .entry((table.to_string(), row_key.clone()))
            .or_insert(next);
        if at == next {
            self.rows.push(PendingRow {
                table: table.to_string(),
                row_key,
                pk,
                hlc,
                columns: Vec::new(),
            });
        }
        &mut self.rows[at]
    }

    pub fn has_pending(&self) -> bool {
        !self.rows.is_empty()
    }

    /// Hands out the pending rows and forgets them; the mode stays.
    pub fn take(&mut self) -> Vec<PendingRow> {
        self.index.clear();
        std::mem::take(&mut self.rows)
    }

    /// Back to immediate signing with nothing pending: the end of a
    /// transaction.
    pub fn clear(&mut self) {
        self.deferred = false;
        self.rows.clear();
        self.index.clear();
    }

    /// Moves pending signature work after `ALTER TABLE ... RENAME TO`.
    pub fn rename_table(&mut self, old: &str, new: &str) {
        for row in &mut self.rows {
            if row.table.eq_ignore_ascii_case(old) {
                row.table = new.to_string();
            }
        }
        self.index.clear();
        for (index, row) in self.rows.iter().enumerate() {
            self.index
                .insert((row.table.clone(), row.row_key.clone()), index);
        }
    }

    /// Drops work for tables removed in the current transaction.
    pub fn retain_tables(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.rows.retain(|row| keep(&row.table));
        self.index.clear();
        for (index, row) in self.rows.iter().enumerate() {
            self.index
                .insert((row.table.clone(), row.row_key.clone()), index);
        }
    }
}
