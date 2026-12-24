//! CRDT write helpers behind [`crate::Database::write`]: parse one
//! statement, reject caller writes to CRDT meta columns, and stamp the
//! statement with the transaction-scoped HLC through
//! [`crate::crdt::transformer::CrdtTransformer`].

use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_FUNCTION_NAME, HLC_TIMESTAMP_COLUMN,
};
use crate::crdt::hlc::{HlcError, HlcService};
use crate::crdt::transformer::CrdtTransformer;
use crate::crdt::trigger::is_crdt_trigger;
use crate::db::core::parsing::parse_single_statement;
use crate::db::core::prefix::strip_main_schema_prefix;
use crate::db::error::DatabaseError;
use rusqlite::Transaction;
use sqlparser::ast::{
    Assignment, AssignmentTarget, ObjectName, OnConflict, OnConflictAction, OnInsert, Query,
    SetExpr, Statement, TableAlias, TableFactor, Visit, Visitor,
};
use std::ops::ControlFlow;
use std::str::FromStr;
use uhlc::Timestamp;

/// Default maximum serialized size of a single CRDT transaction (ADR 0001),
/// the default of [`crate::DatabaseConfig::max_transaction_bytes`]. Larger
/// payloads must use file storage, never CRDT columns.
pub const MAX_CRDT_TRANSACTION_BYTES: usize = 100 * 1024 * 1024;

/// The pragmas a write may run. The foreign-key ones are scoped to the
/// transaction or a no-op inside it (Drizzle migrations issue
/// `PRAGMA foreign_keys=OFF`); the rest only read the schema. Any other
/// pragma could change the connection for later writes, such as
/// `recursive_triggers`, `writable_schema` or `query_only`.
const WRITE_PRAGMAS: &[&str] = &[
    "defer_foreign_keys",
    "foreign_key_check",
    "foreign_key_list",
    "foreign_keys",
    "index_info",
    "index_list",
    "index_xinfo",
    "table_info",
    "table_list",
    "table_xinfo",
];

/// Parses one statement for the CRDT write path.
///
/// Rejects caller-supplied writes to CRDT meta columns. The transformer
/// would otherwise clobber the row-level HLC silently, and a caller-supplied
/// column-HLC map would feed a forged HLC into any signature preimage built
/// over this write — an attacker could then mint a valid signature over an
/// arbitrary HLC. Hard rejection is the only safe choice. `ON CONFLICT … DO
/// UPDATE` assignments are checked by the transformer itself.
///
/// Also rejects every pragma outside [`WRITE_PRAGMAS`], creating or dropping
/// a CRDT trigger, binding a common table expression or table alias with the
/// trigger prefix (SQLite reports it as the accessor, like a trigger), and an `INSERT` or `UPDATE` behind a `WITH` clause: sqlparser
/// reads it as a query, so neither the meta column check nor the
/// transformer would see the write and it would run unstamped.
pub(crate) fn parse_crdt_write(sql: &str) -> Result<Statement, DatabaseError> {
    let statement = parse_single_statement(sql)?;
    if matches!(
        statement,
        Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::StartTransaction { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. }
    ) {
        return Err(DatabaseError::UnsupportedStatement {
            reason: "a write runs inside a transaction the crate owns; it cannot commit, \
                     roll back or nest one"
                .to_string(),
            sql: sql.to_string(),
        });
    }
    if let Statement::Query(query) = &statement {
        if matches!(*query.body, SetExpr::Insert(_) | SetExpr::Update(_)) {
            return Err(DatabaseError::UnsupportedStatement {
                reason: "an INSERT or UPDATE behind a WITH clause cannot be stamped".to_string(),
                sql: sql.to_string(),
            });
        }
    }
    if let Statement::Pragma { name, .. } = &statement {
        let pragma = object_name_last(name)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !WRITE_PRAGMAS.contains(&pragma.as_str()) {
            return Err(DatabaseError::UnsupportedStatement {
                reason: format!(
                    "PRAGMA {pragma} can change the connection beyond this write; only \
                     foreign-key and schema-inspection pragmas are allowed"
                ),
                sql: sql.to_string(),
            });
        }
    }
    let trigger = match &statement {
        Statement::CreateTrigger(create) => object_name_last(&create.name),
        Statement::DropTrigger(drop) => object_name_last(&drop.trigger_name),
        _ => None,
    };
    if trigger.is_some_and(|name| is_crdt_trigger(&name)) {
        return Err(DatabaseError::UnsupportedStatement {
            reason: "the CRDT triggers are managed by the crate".to_string(),
            sql: sql.to_string(),
        });
    }
    let view = match &statement {
        Statement::CreateView(create) => object_name_last(&create.name),
        _ => None,
    };
    if view.is_some_and(|name| is_crdt_trigger(&name)) {
        return Err(DatabaseError::UnsupportedStatement {
            reason: "view names cannot use the reserved CRDT trigger prefix".to_string(),
            sql: sql.to_string(),
        });
    }
    if statement.visit(&mut ReservedBinding).is_break() {
        return Err(DatabaseError::UnsupportedStatement {
            reason: "common table expressions and aliases cannot use the reserved CRDT \
                     trigger prefix"
                .to_string(),
            sql: sql.to_string(),
        });
    }
    if let Some(column) = explicitly_written_columns(&statement)
        .into_iter()
        .find(|c| is_crdt_meta_column(c))
    {
        return Err(DatabaseError::CrdtMetaColumnWriteForbidden { column });
    }
    Ok(statement)
}

/// Breaks at a common table expression or table alias with the CRDT trigger
/// prefix, at any depth.
struct ReservedBinding;

impl Visitor for ReservedBinding {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        let mut ctes = query.with.iter().flat_map(|with| &with.cte_tables);
        break_if_reserved(ctes.any(|cte| is_crdt_trigger(&cte.alias.name.value)))
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        break_if_reserved(alias(factor).is_some_and(|a| is_crdt_trigger(&a.name.value)))
    }
}

fn break_if_reserved(reserved: bool) -> ControlFlow<()> {
    if reserved {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

fn alias(factor: &TableFactor) -> Option<&TableAlias> {
    match factor {
        TableFactor::Table { alias, .. }
        | TableFactor::Derived { alias, .. }
        | TableFactor::TableFunction { alias, .. }
        | TableFactor::Function { alias, .. }
        | TableFactor::UNNEST { alias, .. }
        | TableFactor::JsonTable { alias, .. }
        | TableFactor::OpenJsonTable { alias, .. }
        | TableFactor::NestedJoin { alias, .. }
        | TableFactor::Pivot { alias, .. }
        | TableFactor::Unpivot { alias, .. }
        | TableFactor::MatchRecognize { alias, .. }
        | TableFactor::XmlTable { alias, .. }
        | TableFactor::SemanticView { alias, .. } => alias.as_ref(),
    }
}

/// Stamps `statement` with the transaction's HLC through the CRDT
/// transformer and returns the SQL to run and — for a `CREATE TABLE`,
/// `ALTER TABLE` or `CREATE UNIQUE INDEX` on a synced table — the
/// (lowercased) name of the table whose schema the statement changes.
pub(crate) fn transform_write(
    statement: &mut Statement,
    hlc_timestamp: &Timestamp,
) -> Result<(String, Option<String>), DatabaseError> {
    let schema_changed =
        CrdtTransformer::new().transform_execute_statement(statement, hlc_timestamp)?;
    let sql = strip_main_schema_prefix(&statement.to_string());
    Ok((sql, schema_changed))
}

/// Reads the transaction-scoped HLC, aligns [`HlcService`] with it, and
/// persists it to the HLC row in `haex_crdt_configs_no_sync`. A transaction
/// calls this once, at its first write, and stamps every write with the
/// result, so the transformer's SQL literal and the `current_hlc()` UDF
/// (used by triggers) return the same value.
pub(crate) fn tx_scoped_hlc(
    tx: &Transaction,
    hlc_service: &HlcService,
) -> Result<Timestamp, DatabaseError> {
    let hlc_str: Option<String> = tx
        .query_row(&format!("SELECT {HLC_FUNCTION_NAME}()"), [], |row| {
            row.get(0)
        })
        .map_err(|source| DatabaseError::SqliteStep {
            step: format!("read {HLC_FUNCTION_NAME}()"),
            source,
        })?;
    let hlc_str = hlc_str.ok_or(HlcError::NotInitialized)?;

    let timestamp = Timestamp::from_str(&hlc_str).map_err(|e| DatabaseError::InvalidHlc {
        reason: format!("from {HLC_FUNCTION_NAME}(): {e:?}"),
    })?;

    hlc_service
        .update_with_timestamp(&timestamp)
        .map_err(DatabaseError::from)?;

    HlcService::persist_timestamp(tx, &timestamp).map_err(DatabaseError::from)?;

    Ok(timestamp)
}

/// The columns an INSERT names or an UPDATE assigns, case-folded to
/// lowercase (SQL identifiers are case-insensitive). Empty for a column-less
/// INSERT and for statements that write no named columns (SELECT, DELETE,
/// DDL).
pub(crate) fn explicitly_written_columns(stmt: &Statement) -> Vec<String> {
    match stmt {
        Statement::Insert(insert) => insert
            .columns
            .iter()
            .filter_map(object_name_last)
            .map(|column| column.to_ascii_lowercase())
            .collect(),
        _ => assigned_columns(stmt),
    }
}

/// The columns an UPDATE or an INSERT's `ON CONFLICT DO UPDATE` assigns,
/// case-folded to lowercase. Empty for every other statement.
pub(crate) fn assigned_columns(stmt: &Statement) -> Vec<String> {
    let assignments: &[Assignment] = match stmt {
        Statement::Update(update) if matches!(update.table.relation, TableFactor::Table { .. }) => {
            &update.assignments
        }
        Statement::Insert(insert) => match &insert.on {
            Some(OnInsert::OnConflict(OnConflict {
                action: OnConflictAction::DoUpdate(do_update),
                ..
            })) => &do_update.assignments,
            _ => &[],
        },
        _ => &[],
    };
    assignments
        .iter()
        .flat_map(|assignment| match &assignment.target {
            AssignmentTarget::ColumnName(target) => std::slice::from_ref(target),
            AssignmentTarget::Tuple(targets) => targets.as_slice(),
        })
        .filter_map(object_name_last)
        .map(|column| column.to_ascii_lowercase())
        .collect()
}

/// Returns the unqualified final identifier from an object name.
fn object_name_last(obj: &ObjectName) -> Option<String> {
    obj.0
        .last()
        .and_then(|p| p.as_ident())
        .map(|i| i.value.clone())
}

/// Whether a column is maintained exclusively by the CRDT write path.
pub(crate) fn is_crdt_meta_column(col: &str) -> bool {
    col == HLC_TIMESTAMP_COLUMN || col == COLUMN_HLCS_COLUMN || col == COLUMN_SIGS_COLUMN
}

#[cfg(test)]
mod tests;
