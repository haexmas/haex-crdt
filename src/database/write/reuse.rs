//! What a transaction made of a statement text, kept for its next call in
//! the same transaction (spec 009, research R1).
//!
//! Only a `SELECT`, `INSERT`, `UPDATE` or `DELETE` is kept: every check of
//! [`super::CrdtTransaction::prepare`] besides the size charge depends on
//! the statement and the schema alone, and the schema changes only through
//! another kind of statement or a verbatim copy, both of which clear the
//! table.
//!
//! The table holds at most [`MAX_KEPT_BYTES`] of statement text. A text
//! that does not fit any more is prepared on every call, as before.

use std::collections::HashMap;

/// The result of preparing one statement text.
#[derive(Clone)]
pub(super) struct Reused {
    /// The text to run: rewritten for a write, unchanged for a `SELECT`.
    pub sql: String,
    /// Whether the call's parameters count against the size limit.
    pub charges: bool,
}

/// The most statement text, original and prepared, one transaction keeps.
pub(super) const MAX_KEPT_BYTES: usize = 4 * 1024 * 1024;

/// Statement text to [`Reused`], for the life of one transaction.
#[derive(Default)]
pub(super) struct ReuseTable {
    entries: HashMap<String, Reused>,
    bytes: usize,
}

impl ReuseTable {
    pub fn get(&self, sql: &str) -> Option<&Reused> {
        self.entries.get(sql)
    }

    /// Keeps `reused` for `sql` unless the table is full.
    pub fn insert(&mut self, sql: &str, reused: Reused) {
        let bytes = sql.len().saturating_add(reused.sql.len());
        if self.bytes.saturating_add(bytes) > MAX_KEPT_BYTES {
            return;
        }
        if let Some(previous) = self.entries.insert(sql.to_string(), reused) {
            self.bytes -= sql.len() + previous.sql.len();
        }
        self.bytes += bytes;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
