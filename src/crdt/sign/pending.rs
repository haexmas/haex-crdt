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
//!
//! The statement journal ([`SigningState::begin_statement`]) notes what a
//! statement adds, and [`SigningState::undo_statement`] takes exactly that
//! back from a failed one. SQLite keeps the changes of some failed
//! statements, so [`super::commit::keep_persisted_stamps`] records those
//! again. All of it costs what the statement stamped, not what the
//! transaction holds, so a bulk write stays linear (spec 006).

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

/// What [`PendingRow::add`] changed, so a statement journal can undo it.
struct RowChange {
    column_added: bool,
    /// The HLC the row had before a column with another HLC cleared it.
    hlc_cleared: Option<String>,
}

impl PendingRow {
    fn add(&mut self, column: &str, hlc: Option<&str>) -> RowChange {
        let hlc_cleared = if self.hlc.as_deref() != hlc {
            self.hlc.take()
        } else {
            None
        };
        let column_added = !self.columns.iter().any(|c| c == column);
        if column_added {
            self.columns.push(column.to_string());
        }
        RowChange {
            column_added,
            hlc_cleared,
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
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct SigningState {
    deferred: bool,
    rows: Vec<PendingRow>,
    /// `(table, row key)` to the row's index in `rows`.
    index: HashMap<(String, String), usize>,
    /// What the running statement changed, while one runs.
    journal: Option<StatementJournal>,
}

/// The changes one statement made to the pending columns. Rows from
/// `rows_len` on were added by the statement; the undo entries cover the
/// changes to the rows before them.
#[derive(Debug, Clone, PartialEq)]
struct StatementJournal {
    rows_len: usize,
    undo: Vec<Undo>,
}

#[derive(Debug, Clone, PartialEq)]
enum Undo {
    ColumnAdded { row: usize },
    HlcCleared { row: usize, previous: String },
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
        if let Some(last) = self.rows.len().checked_sub(1) {
            if self.rows[last].is_row(table, pk) {
                self.add_to(last, column, hlc);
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
        let at = self.row_at(table, row_key, Some(pk), hlc.map(str::to_string));
        self.add_to(at, column, hlc);
        Ok(())
    }

    /// Records a stamped column by its row key alone; its HLC and primary
    /// key are read at commit.
    pub fn record(&mut self, column: PendingColumn) {
        let at = self.row_at(&column.table, column.row_key, None, None);
        self.add_to(at, &column.column, None);
    }

    /// The position of the row in `rows`, appended when it is new.
    fn row_at(
        &mut self,
        table: &str,
        row_key: String,
        pk: Option<Vec<(String, SqlValue)>>,
        hlc: Option<String>,
    ) -> usize {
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
        at
    }

    /// Adds `column` to the row at `at` and journals the change when the row
    /// was pending before the running statement.
    fn add_to(&mut self, at: usize, column: &str, hlc: Option<&str>) {
        let change = self.rows[at].add(column, hlc);
        let Some(journal) = self.journal.as_mut() else {
            return;
        };
        if at >= journal.rows_len {
            return;
        }
        if let Some(previous) = change.hlc_cleared {
            journal.undo.push(Undo::HlcCleared { row: at, previous });
        }
        if change.column_added {
            journal.undo.push(Undo::ColumnAdded { row: at });
        }
    }

    /// Starts the journal of a statement; see [`Self::undo_statement`].
    pub fn begin_statement(&mut self) {
        self.journal = Some(StatementJournal {
            rows_len: self.rows.len(),
            undo: Vec::new(),
        });
    }

    /// Keeps what the statement stamped: it succeeded.
    pub fn end_statement(&mut self) {
        self.journal = None;
    }

    /// Takes back what the statement stamped since
    /// [`Self::begin_statement`], because it failed, and returns it. The
    /// rows and the index are then as the statement found them.
    pub fn undo_statement(&mut self) -> Vec<PendingRow> {
        let Some(journal) = self.journal.take() else {
            return Vec::new();
        };
        let mut taken = Vec::new();
        for undo in journal.undo.into_iter().rev() {
            match undo {
                Undo::ColumnAdded { row } => {
                    if let Some(row) = self.rows.get_mut(row) {
                        taken.extend(row.columns.pop().map(|column| PendingRow {
                            table: row.table.clone(),
                            row_key: row.row_key.clone(),
                            pk: row.pk.clone(),
                            hlc: None,
                            columns: vec![column],
                        }));
                    }
                }
                Undo::HlcCleared { row, previous } => {
                    if let Some(row) = self.rows.get_mut(row) {
                        row.hlc = Some(previous);
                    }
                }
            }
        }
        if journal.rows_len <= self.rows.len() {
            for row in self.rows.drain(journal.rows_len..) {
                self.index.remove(&(row.table.clone(), row.row_key.clone()));
                taken.push(row);
            }
        }
        taken
    }

    /// Records again what [`Self::undo_statement`] took back and the rows
    /// still hold.
    pub fn restore(&mut self, rows: Vec<PendingRow>) {
        for row in rows {
            let at = self.row_at(&row.table, row.row_key, row.pk, row.hlc);
            for column in &row.columns {
                let hlc = self.rows[at].hlc.clone();
                self.add_to(at, column, hlc.as_deref());
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.rows.is_empty()
    }

    /// Hands out the pending rows and forgets them; the mode stays.
    pub fn take(&mut self) -> Vec<PendingRow> {
        self.journal = None;
        self.index.clear();
        std::mem::take(&mut self.rows)
    }

    /// Back to immediate signing with nothing pending: the end of a
    /// transaction.
    pub fn clear(&mut self) {
        self.deferred = false;
        self.journal = None;
        self.rows.clear();
        self.index.clear();
    }

    /// Moves pending signature work after `ALTER TABLE ... RENAME TO`.
    /// Drops the statement journal, because the rows are re-indexed; a
    /// statement that renames a table restores a snapshot instead.
    pub fn rename_table(&mut self, old: &str, new: &str) {
        self.journal = None;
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

    /// Renames the pending column `old` of `table` to `new`, in every row of
    /// that table, after a statement renamed it (spec 007): the commit signs
    /// it by name. A row that has `new` pending already, as another entry,
    /// keeps it once (a rename that changes only the case is no duplicate),
    /// and a column renamed to a `_no_sync` name is signed no more: it never
    /// ships. Drops the statement journal; it runs after the statement
    /// succeeded.
    pub fn rename_column(&mut self, table: &str, old: &str, new: &str) {
        self.journal = None;
        for row in &mut self.rows {
            if !row.table.eq_ignore_ascii_case(table) {
                continue;
            }
            let Some(at) = row.columns.iter().position(|c| c.eq_ignore_ascii_case(old)) else {
                continue;
            };
            let elsewhere = row
                .columns
                .iter()
                .enumerate()
                .any(|(i, c)| i != at && c.eq_ignore_ascii_case(new));
            if new.ends_with("_no_sync") || elsewhere {
                row.columns.remove(at);
            } else {
                row.columns[at] = new.to_string();
            }
        }
    }

    /// Forgets the pending column of every row of `table` after a statement
    /// dropped it: there is no value left to sign. Drops the statement
    /// journal; it runs after the statement succeeded.
    pub fn drop_column(&mut self, table: &str, column: &str) {
        self.journal = None;
        for row in &mut self.rows {
            if row.table.eq_ignore_ascii_case(table) {
                row.columns.retain(|c| !c.eq_ignore_ascii_case(column));
            }
        }
    }

    /// Drops work for tables removed in the current transaction.
    /// Drops the statement journal, because rows are removed; it runs after
    /// the statement succeeded.
    pub fn retain_tables(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.journal = None;
        self.rows.retain(|row| keep(&row.table));
        self.index.clear();
        for (index, row) in self.rows.iter().enumerate() {
            self.index
                .insert((row.table.clone(), row.row_key.clone()), index);
        }
    }
}
