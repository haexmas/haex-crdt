//! Extracts table names referenced by a SQL statement via AST traversal.
//! Used by the executor to route permission checks and CRDT decisions per
//! target table.

use crate::db::core::parsing::parse_single_statement;
use crate::db::error::DatabaseError;
use sqlparser::ast::{
    FromTable, ObjectName, Query, SetExpr, Statement, TableFactor, TableObject, Visit, Visitor,
};
use std::ops::ControlFlow;

pub fn extract_table_names_from_sql(sql: &str) -> Result<Vec<String>, DatabaseError> {
    let statement = parse_single_statement(sql)?;
    Ok(extract_table_names_from_statement(&statement))
}

/// Returns the first table reference from the statement, or `None` if none
/// is present (e.g. a bare `SELECT 1`).
pub fn extract_primary_table_name_from_sql(sql: &str) -> Result<Option<String>, DatabaseError> {
    let table_names = extract_table_names_from_sql(sql)?;
    Ok(table_names.into_iter().next())
}

/// Every table the statement reads or writes, each once, without common
/// table expressions. The target of a write or schema change comes first,
/// for a query the first table of its `FROM` clause.
pub fn extract_table_names_from_statement(statement: &Statement) -> Vec<String> {
    let mut collect = CollectTables {
        tables: leading_tables(statement),
        ctes: Vec::new(),
        scopes: Vec::new(),
    };
    // The visitor never breaks.
    let _ = statement.visit(&mut collect);
    collect.tables
}

/// The tables that lead the result. The visitor meets a subquery in the
/// column list before the `FROM` clause, and no `DROP` name at all.
fn leading_tables(statement: &Statement) -> Vec<String> {
    match statement {
        Statement::Query(query) => first_of_query(query, &mut Vec::new()).into_iter().collect(),
        Statement::Insert(insert) => match &insert.table {
            TableObject::TableName(name) => vec![name.to_string()],
            _ => Vec::new(),
        },
        Statement::Update(update) => first_of_factor(&update.table.relation, &mut Vec::new())
            .into_iter()
            .collect(),
        Statement::Delete(delete) => {
            let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
            from.iter()
                .filter_map(|table| first_of_factor(&table.relation, &mut Vec::new()))
                .chain(delete.tables.iter().map(ToString::to_string))
                .collect()
        }
        Statement::CreateTable(create) => vec![create.name.to_string()],
        Statement::CreateTrigger(create) => vec![create.table_name.to_string()],
        Statement::CreateIndex(create_index) => vec![create_index.table_name.to_string()],
        Statement::AlterTable(alter) => vec![alter.name.to_string()],
        Statement::Drop { names, .. } => names.iter().map(ToString::to_string).collect(),
        Statement::Truncate(truncate) => truncate
            .table_names
            .iter()
            .map(|table| table.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// The first table in a `FROM` clause of `query` that is not one of `ctes`.
fn first_of_query(query: &Query, ctes: &mut Vec<String>) -> Option<String> {
    let outer = ctes.len();
    push_ctes(query, ctes);
    let first = first_of_set_expr(&query.body, ctes);
    ctes.truncate(outer);
    first
}

fn first_of_set_expr(body: &SetExpr, ctes: &mut Vec<String>) -> Option<String> {
    match body {
        SetExpr::Select(select) => select.from.iter().find_map(|table| {
            first_of_factor(&table.relation, ctes).or_else(|| {
                table
                    .joins
                    .iter()
                    .find_map(|join| first_of_factor(&join.relation, ctes))
            })
        }),
        SetExpr::Query(query) => first_of_query(query, ctes),
        SetExpr::SetOperation { left, right, .. } => {
            first_of_set_expr(left, ctes).or_else(|| first_of_set_expr(right, ctes))
        }
        SetExpr::Insert(statement) | SetExpr::Update(statement) | SetExpr::Delete(statement) => {
            leading_tables(statement).into_iter().next()
        }
        _ => None,
    }
}

fn first_of_factor(factor: &TableFactor, ctes: &mut Vec<String>) -> Option<String> {
    match factor {
        TableFactor::Table { name, .. } => (!is_cte(name, ctes)).then(|| name.to_string()),
        TableFactor::Derived { subquery, .. } => first_of_query(subquery, ctes),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => first_of_factor(&table_with_joins.relation, ctes).or_else(|| {
            table_with_joins
                .joins
                .iter()
                .find_map(|join| first_of_factor(&join.relation, ctes))
        }),
        _ => None,
    }
}

/// SQLite lets every expression of one `WITH` clause name any other of it,
/// so all of them are in scope for the whole query.
fn push_ctes(query: &Query, ctes: &mut Vec<String>) {
    let with = query.with.iter().flat_map(|with| &with.cte_tables);
    ctes.extend(with.map(|cte| cte.alias.name.value.clone()));
}

/// A schema-qualified name is always the table, never an expression.
fn is_cte(name: &ObjectName, ctes: &[String]) -> bool {
    let [part] = name.0.as_slice() else {
        return false;
    };
    part.as_ident().is_some_and(|ident| {
        ctes.iter()
            .any(|cte| cte.eq_ignore_ascii_case(&ident.value))
    })
}

struct CollectTables {
    tables: Vec<String>,
    /// The common table expressions in scope, and where each query's begin.
    ctes: Vec<String>,
    scopes: Vec<usize>,
}

impl Visitor for CollectTables {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        self.scopes.push(self.ctes.len());
        push_ctes(query, &mut self.ctes);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _query: &Query) -> ControlFlow<()> {
        if let Some(outer) = self.scopes.pop() {
            self.ctes.truncate(outer);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        let name = relation.to_string();
        if !is_cte(relation, &self.ctes) && !self.tables.contains(&name) {
            self.tables.push(name);
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests;
