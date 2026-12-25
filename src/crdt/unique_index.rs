//! The `UNIQUE` indexes of a table other than its key, read once in the
//! shape both setup and apply need: setup refuses the ones no rule can
//! resolve, apply resolves collisions on the others.

use rusqlite::{Connection, OptionalExtension, Result};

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
    /// Whether one of the index's columns is an expression or a generated
    /// column: neither has a cell of its own to claim a value with.
    pub has_expression: bool,
    /// Whether this index adds no uniqueness beyond the table's key.
    pub redundant_with_primary_key: bool,
    /// Whether the name ends in `_merge`. An inline `UNIQUE` is named
    /// `sqlite_autoindex_<table>_<n>` and so never is one.
    pub is_merge: bool,
}

/// A plain column in a unique index and the collation used by that index.
pub(crate) struct UniqueColumn {
    pub name: String,
    pub collation: String,
}

/// Key columns with their index collations, or the integer rowid alias.
pub(crate) fn primary_key(
    conn: &Connection,
    table_name: &str,
) -> Result<(Vec<UniqueColumn>, bool)> {
    let primary_key_index: Option<String> = conn
        .query_row(
            "SELECT name FROM pragma_index_list(?1) WHERE origin = 'pk'",
            [table_name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match primary_key_index {
        Some(name) => {
            let mut stmt = conn.prepare(
                "SELECT name, coll FROM pragma_index_xinfo(?1) \
                     WHERE key = 1 ORDER BY seqno",
            )?;
            let rows = stmt.query_map([name], |row| {
                Ok(UniqueColumn {
                    name: row.get(0)?,
                    collation: row.get(1)?,
                })
            })?;
            (rows.collect::<Result<_>>()?, false)
        }
        None => {
            // SQLite omits a primary-key index for an INTEGER PRIMARY KEY
            // rowid alias. Its values are integers, so an extra unique
            // index on that same column cannot add a collation rule.
            let mut stmt =
                conn.prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?;
            let rows = stmt.query_map([table_name], |row| {
                Ok(UniqueColumn {
                    name: row.get(0)?,
                    collation: String::new(),
                })
            })?;
            (rows.collect::<Result<_>>()?, true)
        }
    })
}

/// The table's `UNIQUE` indexes, its primary key left out.
pub(crate) fn unique_indexes(conn: &Connection, table_name: &str) -> Result<Vec<UniqueIndex>> {
    let (primary_key, rowid_alias) = primary_key(conn, table_name)?;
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
    let generated: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden IN (2, 3)")?;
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
        let has_expression = key_columns.iter().any(|(cid, name, _)| {
            *cid == -2 || name.as_ref().is_some_and(|name| generated.contains(name))
        });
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
        let redundant_with_primary_key = !partial
            && !has_expression
            && columns.len() == primary_key.len()
            && columns.iter().all(|column| {
                primary_key.iter().any(|key| {
                    column.name.eq_ignore_ascii_case(&key.name)
                        && (rowid_alias || column.collation.eq_ignore_ascii_case(&key.collation))
                })
            });
        indexes.push(UniqueIndex {
            is_merge: name.ends_with(MERGE_INDEX_SUFFIX),
            name,
            columns,
            nullable,
            partial,
            has_expression,
            redundant_with_primary_key,
        });
    }
    Ok(indexes)
}

#[cfg(test)]
mod tests;
