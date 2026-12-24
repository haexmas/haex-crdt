use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::insert_transformer::InsertTransformer;
use crate::crdt::metadata::create_hlc_assignment;
use crate::db::core::parsing::bare_words;
use crate::db::error::DatabaseError;
use sqlparser::ast::{
    AlterTable, Assignment, AssignmentTarget, ColumnDef, ColumnOption, ColumnOptionDef,
    CreateTable, DataType, Expr, Ident, ObjectName, ObjectNamePart, Query, Select, SetExpr,
    SqliteOnConflict, Statement, TableFactor, TableObject, Value,
};
use std::borrow::Cow;
use uhlc::Timestamp;

/// Whether every assignment targets a `_no_sync` column, the same predicate
/// the trigger installer uses to leave a column untracked. The write path
/// passes the names as the schema stores them.
pub(crate) fn assigns_only_no_sync(assignments: &[Assignment]) -> bool {
    let is_no_sync = |name: &ObjectName| {
        name.0
            .last()
            .and_then(|part| part.as_ident())
            .is_some_and(|ident| ident.value.ends_with("_no_sync"))
    };
    !assignments.is_empty()
        && assignments
            .iter()
            .all(|assignment| match &assignment.target {
                AssignmentTarget::ColumnName(name) => is_no_sync(name),
                AssignmentTarget::Tuple(names) => names.iter().all(is_no_sync),
            })
}

/// Konfiguration für CRDT-Spalten
#[derive(Clone)]
struct CrdtColumns {
    hlc_timestamp: &'static str,
    column_hlcs: &'static str,
    column_sigs: &'static str,
}

impl CrdtColumns {
    const DEFAULT: Self = Self {
        hlc_timestamp: HLC_TIMESTAMP_COLUMN,
        column_hlcs: COLUMN_HLCS_COLUMN,
        column_sigs: COLUMN_SIGS_COLUMN,
    };

    /// Fügt CRDT-Spalten zu einer Tabellendefinition hinzu
    /// Überschreibt vorhandene Spalten mit den gleichen Namen, um korrekte Datentypen zu garantieren
    fn add_to_table_definition(&self, columns: &mut Vec<ColumnDef>) {
        // Remove existing CRDT columns if present
        columns.retain(|c| {
            c.name.value != self.hlc_timestamp
                && c.name.value != self.column_hlcs
                && c.name.value != self.column_sigs
        });

        // Add all CRDT columns with correct types
        columns.push(ColumnDef {
            name: Ident::new(self.hlc_timestamp),
            data_type: DataType::String(None),
            options: vec![],
        });

        columns.push(ColumnDef {
            name: Ident::new(self.column_hlcs),
            data_type: DataType::String(None),
            options: vec![],
        });

        // Per-column author signatures (parallel to column_hlcs). Emitted as
        // `<sigs_column> TEXT NOT NULL DEFAULT '{}'` so that pre-existing
        // rows and inserts that don't yet know about the column still land
        // with a valid empty map.
        columns.push(ColumnDef {
            name: Ident::new(self.column_sigs),
            data_type: DataType::String(None),
            options: vec![
                ColumnOptionDef {
                    name: None,
                    option: ColumnOption::NotNull,
                },
                ColumnOptionDef {
                    name: None,
                    option: ColumnOption::Default(Expr::Value(
                        Value::SingleQuotedString("{}".to_string()).into(),
                    )),
                },
            ],
        });
    }
}

pub struct CrdtTransformer {
    columns: CrdtColumns,
}

impl Default for CrdtTransformer {
    fn default() -> Self {
        Self::new()
    }
}

impl CrdtTransformer {
    pub fn new() -> Self {
        Self {
            columns: CrdtColumns::DEFAULT,
        }
    }

    /// Prüft, ob eine Tabelle CRDT-Synchronisation unterstützen soll
    ///
    /// Tables are excluded from CRDT if they end with `_no_sync`.
    ///
    /// This applies to both:
    /// - Internal tables (e.g., `haex_crdt_configs_no_sync`)
    /// - Extension tables (e.g., `ext_myapp_session_no_sync`)
    ///
    /// Examples:
    /// - `haex_extensions` → CRDT-enabled (synced)
    /// - `haex_crdt_configs_no_sync` → No CRDT (internal metadata)
    /// - `ext_myapp_settings` → CRDT-enabled (synced)
    /// - `ext_myapp_cache_no_sync` → No CRDT (local cache)
    fn is_crdt_sync_table(&self, name: &ObjectName) -> bool {
        let table_name = self.normalize_table_name(name);

        // Exclude tables ending with _no_sync
        if table_name.ends_with("_no_sync") {
            return false;
        }

        true
    }

    /// Normalisiert Tabellennamen (entfernt Anführungszeichen und Schema-Präfix wie "main.")
    fn normalize_table_name(&self, name: &ObjectName) -> Cow<'_, str> {
        // Get the last part of the ObjectName (the actual table name without schema)
        // This handles cases like "main.tablename" where we only want "tablename"
        let table_name = name
            .0
            .last()
            .map(|part| match part {
                ObjectNamePart::Identifier(ident) => ident.value.clone(),
                ObjectNamePart::Function(func) => func.name.to_string(),
            })
            .unwrap_or_else(|| name.to_string());

        // SQLite's NOCASE collation folds ASCII only; preserve non-ASCII
        // identifier spelling so schema lookups still find the same table.
        let name_str = table_name.to_ascii_lowercase();
        Cow::Owned(name_str.trim_matches('`').trim_matches('"').to_string())
    }

    /// Transformiert ein SELECT Statement rekursiv (FROM- und JOIN-Subqueries).
    /// Deletes sind Hard-Deletes plus ein Event-Row im Delete-Log — Haupt-
    /// Tabellen führen keine Soft-Delete-Spalte, daher gibt es hier nichts
    /// mehr zu filtern. Die Funktion bleibt als Rekursionseinstieg für
    /// verschachtelte Queries.
    fn transform_select(&self, select: &mut Select) {
        for table_with_joins in &mut select.from {
            self.transform_table_factor(&mut table_with_joins.relation);
            for join in &mut table_with_joins.joins {
                self.transform_table_factor(&mut join.relation);
            }
        }
    }

    /// Transformiert einen TableFactor rekursiv (für Subqueries in FROM)
    fn transform_table_factor(&self, table_factor: &mut TableFactor) {
        match table_factor {
            TableFactor::Derived { subquery, .. } => {
                // Rekursiv die Subquery transformieren
                self.transform_query(subquery);
            }
            TableFactor::TableFunction { .. } => {
                // Table functions können auch Subqueries enthalten, aber das ist selten
            }
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => {
                // Nested joins rekursiv behandeln
                self.transform_table_factor(&mut table_with_joins.relation);
                for join in &mut table_with_joins.joins {
                    self.transform_table_factor(&mut join.relation);
                }
            }
            _ => {
                // Table, UNNEST, etc. - keine weitere Transformation nötig
            }
        }
    }

    /// Transformiert eine Query rekursiv (SELECT, UNION, etc.)
    pub fn transform_query(&self, query: &mut Query) {
        self.transform_set_expr(&mut query.body);
    }

    /// Transformiert einen SetExpr rekursiv
    fn transform_set_expr(&self, set_expr: &mut SetExpr) {
        match set_expr {
            SetExpr::Select(select) => {
                self.transform_select(select);
            }
            SetExpr::Query(query) => {
                self.transform_query(query);
            }
            SetExpr::SetOperation { left, right, .. } => {
                self.transform_set_expr(left);
                self.transform_set_expr(right);
            }
            _ => {
                // Values, Insert, Update, Delete, Merge, Table - keine Transformation nötig
            }
        }
    }

    fn add_crdt_columns_to_create_table(
        &self,
        create_table: &mut CreateTable,
    ) -> Result<(), DatabaseError> {
        if create_table.query.is_some() {
            return Err(DatabaseError::UnsupportedStatement {
                sql: create_table.to_string(),
                reason: "CREATE TABLE ... AS SELECT is not supported for CRDT-synced tables"
                    .to_string(),
            });
        }

        if replaces_rows_on_conflict(&create_table.to_string()) {
            return Err(DatabaseError::UnsupportedStatement {
                sql: create_table.to_string(),
                reason: REPLACE_CONSTRAINT_REASON.to_string(),
            });
        }

        self.columns
            .add_to_table_definition(&mut create_table.columns);
        Ok(())
    }

    // =================================================================
    // ÖFFENTLICHE API-METHODEN
    // =================================================================

    /// Transformiert ein SQL Statement für CRDT-Synchronisation
    ///
    /// Gibt `Some(table_name)` zurück wenn das Schema modifiziert wurde (CREATE TABLE, ALTER TABLE,
    /// CREATE UNIQUE INDEX)
    /// Gibt `None` zurück für Daten-Operationen (INSERT, UPDATE, DELETE)
    pub fn transform_execute_statement(
        &self,
        stmt: &mut Statement,
        hlc_timestamp: &Timestamp,
    ) -> Result<Option<String>, DatabaseError> {
        match stmt {
            Statement::Query(query) => {
                // Recurse into subqueries. Hard-delete + delete-log model: main
                // tables never carry a soft-delete column, so nothing to filter.
                self.transform_query(query);
                Ok(None)
            }
            Statement::CreateTable(create_table) => {
                if self.is_crdt_sync_table(&create_table.name) {
                    self.add_crdt_columns_to_create_table(create_table)?;
                    Ok(Some(
                        self.normalize_table_name(&create_table.name).into_owned(),
                    ))
                } else {
                    Ok(None)
                }
            }
            Statement::Insert(insert_stmt) => {
                if let TableObject::TableName(name) = &insert_stmt.table {
                    if self.is_crdt_sync_table(name) {
                        if insert_stmt.replace_into
                            || matches!(insert_stmt.or, Some(SqliteOnConflict::Replace))
                        {
                            return Err(DatabaseError::UnsupportedStatement {
                                sql: insert_stmt.to_string(),
                                reason: "INSERT OR REPLACE removes the old row without a \
                                         delete-log entry; use DELETE then INSERT, or \
                                         ON CONFLICT DO UPDATE"
                                    .to_string(),
                            });
                        }
                        let insert_transformer = InsertTransformer::new();
                        insert_transformer.transform_insert(insert_stmt, hlc_timestamp)?;
                    }
                }
                Ok(None)
            }
            Statement::Update(update) => {
                if let TableFactor::Table { name, .. } = &update.table.relation {
                    // A UNIQUE conflict under OR REPLACE deletes the other row
                    // without firing the delete trigger, like INSERT OR REPLACE.
                    if self.is_crdt_sync_table(name)
                        && matches!(update.or, Some(SqliteOnConflict::Replace))
                    {
                        return Err(DatabaseError::UnsupportedStatement {
                            sql: update.to_string(),
                            reason: "UPDATE OR REPLACE removes a conflicting row without a \
                                     delete-log entry; DELETE the conflicting row first"
                                .to_string(),
                        });
                    }
                    // An UPDATE confined to `_no_sync` columns changes nothing
                    // that syncs (the update trigger tracks no other column), so
                    // it must not move the row HLC: delete propagation compares
                    // against it, and a device-local edit would otherwise shield
                    // the row from a newer remote delete.
                    if self.is_crdt_sync_table(name) && !assigns_only_no_sync(&update.assignments) {
                        // Add HLC timestamp assignment. Hard-delete + delete-log
                        // model: no soft-deleted rows live in the target table,
                        // so there is nothing to filter out.
                        update.assignments.push(create_hlc_assignment(
                            self.columns.hlc_timestamp,
                            hlc_timestamp,
                        ));
                    }
                }
                Ok(None)
            }
            Statement::Delete(_) => {
                // DELETE stays DELETE. The BEFORE-DELETE trigger writes a row
                // into haex_deleted_rows, and the CRDT apply-path propagates
                // that to the target table on remotes.
                Ok(None)
            }
            Statement::AlterTable(AlterTable { name, .. }) => {
                if self.is_crdt_sync_table(name) {
                    Ok(Some(self.normalize_table_name(name).into_owned()))
                } else {
                    Ok(None)
                }
            }
            Statement::CreateIndex(index) => {
                // A UNIQUE index on a synced table must pass the setup rules
                // in the write that creates it, not first at the next open.
                if index.unique && self.is_crdt_sync_table(&index.table_name) {
                    Ok(Some(
                        self.normalize_table_name(&index.table_name).into_owned(),
                    ))
                } else {
                    Ok(None)
                }
            }
            _ => Ok(None),
        }
    }

    /// Transforms a DDL statement (CREATE TABLE) to add CRDT columns. Used
    /// by migrations to ensure all syncable tables get the row-level HLC
    /// column and the column-HLC map (see the constants in
    /// [`crate::crdt::columns`]).
    ///
    /// Returns the transformed SQL string, or the original if no transformation was needed.
    pub fn transform_ddl_statement(&self, sql: &str) -> Result<String, DatabaseError> {
        use sqlparser::dialect::SQLiteDialect;
        use sqlparser::parser::Parser;

        let dialect = SQLiteDialect {};
        let mut statements =
            Parser::parse_sql(&dialect, sql).map_err(|source| DatabaseError::ParseError {
                sql: sql.to_string(),
                source,
            })?;

        if statements.is_empty() {
            return Ok(sql.to_string());
        }

        let mut changed = false;
        for stmt in &mut statements {
            if let Statement::CreateTable(create_table) = stmt {
                if self.is_crdt_sync_table(&create_table.name) {
                    self.add_crdt_columns_to_create_table(create_table)?;
                    changed = true;
                }
            }
        }

        if !changed {
            return Ok(sql.to_string());
        }

        Ok(statements
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "))
    }
}

/// Why a synced table may not declare a REPLACE conflict clause.
pub(crate) const REPLACE_CONSTRAINT_REASON: &str =
    "a PRIMARY KEY or UNIQUE constraint with ON CONFLICT REPLACE removes the old row \
     without a delete-log entry; use the default conflict resolution";

/// Whether a table definition lets a PRIMARY KEY or UNIQUE conflict replace
/// the existing row: SQLite then deletes that row without firing the delete
/// trigger. `NOT NULL ON CONFLICT REPLACE` only substitutes the column
/// default and stays allowed. Works on the tokens, because sqlparser does
/// not parse table-level conflict clauses that SQLite accepts; literals,
/// quoted identifiers and comments are not read as the clause. A definition
/// that does not tokenize counts as replacing, so it is refused.
pub(crate) fn replaces_rows_on_conflict(table_sql: &str) -> bool {
    let Some(words) = bare_words(table_sql) else {
        return true;
    };
    words.windows(3).enumerate().any(|(i, window)| {
        window == ["ON", "CONFLICT", "REPLACE"]
            && !(i >= 2 && words[i - 2] == "NOT" && words[i - 1] == "NULL")
    })
}

#[cfg(test)]
mod tests;
