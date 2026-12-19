//! The `UNIQUE` indexes of a table other than its key, read once in the
//! shape both setup and apply need: setup refuses the ones no rule can
//! resolve, apply resolves collisions on the others.

use rusqlite::{Connection, Result};

/// Suffix of a merge index's name: its collisions merge two rows into one.
const MERGE_INDEX_SUFFIX: &str = "_merge";

/// A `UNIQUE` index of a table other than its primary key.
pub(crate) struct UniqueIndex {
    pub name: String,
    /// The index's plain columns in index order; an expression adds none.
    pub columns: Vec<UniqueColumn>,
    /// The plain columns that admit `NULL`, key columns left out, in table
    /// order.
    pub nullable: Vec<String>,
    /// Whether the index has a `WHERE` clause.
    pub partial: bool,
    /// Whether one of the index's columns is an expression.
    pub has_expression: bool,
    /// Whether the name ends in `_merge`. An inline `UNIQUE` is named
    /// `sqlite_autoindex_<table>_<n>` and so never is one.
    pub is_merge: bool,
}

/// A plain column in a unique index and the collation used by that index.
pub(crate) struct UniqueColumn {
    pub name: String,
    pub collation: String,
}

/// The table's `UNIQUE` indexes, its primary key left out.
pub(crate) fn unique_indexes(conn: &Connection, table_name: &str) -> Result<Vec<UniqueIndex>> {
    let listed: Vec<(String, bool)> = {
        let mut stmt = conn.prepare(
            "SELECT name, partial FROM pragma_index_list(?1) \
             WHERE \"unique\" = 1 AND origin <> 'pk'",
        )?;
        let rows = stmt.query_map([table_name], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<_>>()?
    };
    let nullable_columns: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info(?1) WHERE \"notnull\" = 0 AND pk = 0")?;
        let rows = stmt.query_map([table_name], |row| row.get(0))?;
        rows.collect::<Result<_>>()?
    };
    let mut indexes = Vec::with_capacity(listed.len());
    for (name, partial) in listed {
        let key_columns: Vec<(i64, Option<String>, Option<String>)> = {
            let mut stmt = conn.prepare(
                "SELECT cid, name, coll FROM pragma_index_xinfo(?1) \
                 WHERE key = 1 ORDER BY seqno",
            )?;
            let rows =
                stmt.query_map([&name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<Result<_>>()?
        };
        let has_expression = key_columns.iter().any(|(cid, _, _)| *cid == -2);
        let columns: Vec<UniqueColumn> = key_columns
            .into_iter()
            .filter_map(|(_, name, collation)| {
                Some(UniqueColumn {
                    name: name?,
                    collation: collation?,
                })
            })
            .collect();
        let nullable = nullable_columns
            .iter()
            .filter(|column| columns.iter().any(|c| &c.name == *column))
            .cloned()
            .collect();
        indexes.push(UniqueIndex {
            is_merge: name.ends_with(MERGE_INDEX_SUFFIX),
            name,
            columns,
            nullable,
            partial,
            has_expression,
        });
    }
    Ok(indexes)
}

#[cfg(test)]
mod tests;
