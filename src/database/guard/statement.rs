//! What a guarded write refuses from the parsed statement, because SQLite's
//! authorizer cannot judge it: a trigger body and a view are authorized only
//! when a later statement runs them, which may be an unguarded one, and
//! `ALTER TABLE` reports the old name of a renamed table only.

use std::ops::ControlFlow;

use sqlparser::ast::{
    AlterTableOperation, Expr, FromTable, ObjectName, RenameTableNameKind, Statement, TableFactor,
    TableObject, Visit, Visitor,
};

use super::is_crate_table;
use crate::crdt::columns::{CONFLICTS_TABLE, SIGN_FUNCTION_NAME};
use crate::database::schema::NO_SYNC_SUFFIX;
use crate::db::core::execute::{assigned_columns, explicitly_written_columns, is_crdt_meta_column};
use crate::db::error::DatabaseError;

pub(crate) fn check_guarded_statement(
    statement: &Statement,
    sql: &str,
) -> Result<(), DatabaseError> {
    let refusal = match statement {
        Statement::AlterTable(alter) => alter
            .operations
            .iter()
            .any(|operation| {
                matches!(
                    operation,
                    AlterTableOperation::RenameTable {
                        table_name: RenameTableNameKind::To(name) | RenameTableNameKind::As(name),
                    } if names_crate_table(name)
                )
            })
            .then_some("a table cannot take the name of a bookkeeping table"),
        // A body that cannot be walked is refused, not trusted.
        Statement::CreateTrigger(create) => match &create.statements {
            Some(body) if create.exec_body.is_none() => {
                let mut inspect = Inspect { trigger: true };
                (create.condition.visit(&mut inspect).is_break()
                    || body.visit(&mut inspect).is_break())
                .then_some(
                    "a trigger may only read, or write tables of the caller; it cannot write \
                     bookkeeping tables or CRDT columns, read the conflict log or sign",
                )
            }
            _ => Some("the trigger body cannot be inspected"),
        },
        Statement::CreateView(create) => create
            .query
            .visit(&mut Inspect { trigger: false })
            .is_break()
            .then_some("a view cannot call the signing function or read the conflict log"),
        _ => None,
    };
    match refusal {
        Some(reason) => Err(DatabaseError::UnsupportedStatement {
            reason: reason.to_string(),
            sql: sql.to_string(),
        }),
        None => Ok(()),
    }
}

/// Breaks at a call of the signing function, at the conflict log, which no
/// guarded SQL may read, and, in a trigger body, at a statement that is not a read or a write of a table of the caller.
struct Inspect {
    trigger: bool,
}

impl Visitor for Inspect {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Function(function) if names(&function.name, is_sign_function) => {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        if names(relation, |name| name.eq_ignore_ascii_case(CONFLICTS_TABLE)) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        if !self.trigger {
            return ControlFlow::Continue(());
        }
        let allowed = match statement {
            Statement::Query(_) => true,
            Statement::Insert(insert) => {
                matches!(&insert.table, TableObject::TableName(name)
                    if !names_crate_table(name)
                        // Without a column list the values reach the CRDT columns by position.
                        && (!insert.columns.is_empty()
                            || names(name, |table| table.ends_with(NO_SYNC_SUFFIX))))
            }
            Statement::Update(update) => is_callers_table(&update.table.relation),
            Statement::Delete(delete) => {
                let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) =
                    &delete.from;
                delete.tables.iter().all(|name| !names_crate_table(name))
                    && from.iter().all(|table| is_callers_table(&table.relation))
            }
            _ => false,
        };
        let forges_metadata = explicitly_written_columns(statement)
            .iter()
            .chain(&assigned_columns(statement))
            .any(|column| is_crdt_meta_column(column));
        if allowed && !forges_metadata {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }
}

fn is_callers_table(factor: &TableFactor) -> bool {
    matches!(factor, TableFactor::Table { name, .. } if !names_crate_table(name))
}

fn is_sign_function(name: &str) -> bool {
    name.eq_ignore_ascii_case(SIGN_FUNCTION_NAME)
}

fn names_crate_table(name: &ObjectName) -> bool {
    names(name, is_crate_table)
}

/// Whether the unqualified part of `name` satisfies `test`.
fn names(name: &ObjectName, test: impl Fn(&str) -> bool) -> bool {
    name.0
        .last()
        .and_then(|part| part.as_ident())
        .is_some_and(|ident| test(&ident.value))
}
