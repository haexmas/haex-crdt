//! What a transaction made of a statement text, kept for its next call in
//! the same transaction (spec 009, research R1).
//!
//! Only a `SELECT`, `INSERT`, `UPDATE` or `DELETE` is kept: every check of
//! [`super::CrdtTransaction::prepare`] besides the size charge depends on
//! the statement and the schema alone, and the schema changes only through
//! another kind of statement or a verbatim copy, both of which clear the
//! table.

use std::collections::HashMap;

/// The result of preparing one statement text.
#[derive(Clone)]
pub(super) struct Reused {
    /// The text to run: rewritten for a write, unchanged for a `SELECT`.
    pub sql: String,
    /// Whether the call's parameters count against the size limit.
    pub charges: bool,
}

/// Statement text to [`Reused`], for the life of one transaction.
#[derive(Default)]
pub(super) struct ReuseTable {
    entries: HashMap<String, Reused>,
}

impl ReuseTable {
    pub fn get(&self, sql: &str) -> Option<&Reused> {
        self.entries.get(sql)
    }

    pub fn insert(&mut self, sql: &str, reused: Reused) {
        self.entries.insert(sql.to_string(), reused);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
