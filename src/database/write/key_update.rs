//! The columns a write assigns in a synced table: none of the primary key,
//! each spelled as the schema stores it.

use rusqlite::Transaction;
use sqlparser::ast::{
    AssignmentTarget, ObjectName, ObjectNamePart, OnConflictAction, OnInsert, Statement,
    TableFactor, TableObject,
};

use crate::crdt::columns::HLC_TIMESTAMP_COLUMN;
use crate::db::core::execute::assigned_columns;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// Refuses an assignment to a primary-key column and respells every other
/// assigned column as stored: the transformer, like the triggers and the
/// scanner, decides by the stored name what an assignment stamps, and the
/// column HLC map is keyed by it.
///
/// An UPDATE (or an `ON CONFLICT DO UPDATE`) of a primary-key column of a
/// synced table is not a rename: the peers key every column HLC and the
/// delete log by the old key, so the row would fork. Use DELETE and INSERT
/// instead. `rowid`, `oid` and `_rowid_` count as the key unless a real
/// column carries that name: on a table whose key is an INTEGER PRIMARY KEY
/// they are that key.
pub(super) fn check_assigned_columns(
    tx: &Transaction<'_>,
    statement: &mut Statement,
) -> Result<()> {
    let name = match &*statement {
        Statement::Update(update) => match &update.table.relation {
            TableFactor::Table { name, .. } => name,
            _ => return Ok(()),
        },
        Statement::Insert(insert) => match &insert.table {
            TableObject::TableName(name) => name,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    let Some(table) = name.0.last().and_then(|p| p.as_ident()) else {
        return Ok(());
    };
    let assigned = assigned_columns(statement);
    if assigned.is_empty() {
        return Ok(());
    }
    let mut stmt = tx
        .prepare("SELECT name, pk FROM pragma_table_info(?1)")
        .map_err(DatabaseError::from)?;
    let columns: Vec<(String, i64)> = stmt
        .query_map([&table.value], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(DatabaseError::from)?
        .collect::<rusqlite::Result<_>>()
        .map_err(DatabaseError::from)?;
    if !columns.iter().any(|(c, _)| c == HLC_TIMESTAMP_COLUMN) {
        return Ok(());
    }
    let is_column = |name: &str| columns.iter().any(|(c, _)| c.eq_ignore_ascii_case(name));
    let key = columns
        .iter()
        .find(|(c, pk)| *pk > 0 && assigned.contains(&c.to_ascii_lowercase()))
        .map(|(c, _)| c.as_str())
        .or_else(|| {
            assigned
                .iter()
                .map(String::as_str)
                .find(|c| ["rowid", "oid", "_rowid_"].contains(c) && !is_column(c))
        });
    if let Some(key) = key {
        return Err(DatabaseError::UnsupportedStatement {
            sql: statement.to_string(),
            reason: format!(
                "assigning primary-key column '{key}' would fork the row across peers; \
                 DELETE and INSERT instead"
            ),
        }
        .into());
    }
    use_stored_names(statement, &columns);
    Ok(())
}

/// SQLite matches column names without regard to ASCII case.
fn use_stored_names(statement: &mut Statement, columns: &[(String, i64)]) {
    let assignments = match statement {
        Statement::Update(update) => &mut update.assignments,
        Statement::Insert(insert) => match &mut insert.on {
            Some(OnInsert::OnConflict(conflict)) => match &mut conflict.action {
                OnConflictAction::DoUpdate(do_update) => &mut do_update.assignments,
                OnConflictAction::DoNothing => return,
            },
            _ => return,
        },
        _ => return,
    };
    let respell = |target: &mut ObjectName| {
        if let Some(ObjectNamePart::Identifier(ident)) = target.0.last_mut() {
            if let Some((stored, _)) = columns
                .iter()
                .find(|(column, _)| column.eq_ignore_ascii_case(&ident.value))
            {
                ident.value.clone_from(stored);
            }
        }
    };
    for assignment in assignments {
        match &mut assignment.target {
            AssignmentTarget::ColumnName(target) => respell(target),
            AssignmentTarget::Tuple(targets) => targets.iter_mut().for_each(respell),
        }
    }
}
