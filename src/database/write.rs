//! Transactional write path on [`Database`].
//!
//! [`Database::write`] opens one SQLite transaction and hands the caller a
//! [`CrdtTransaction`]. Every write in it runs through the CRDT transformer,
//! so the caller never stamps the HLC by hand, and all writes share the
//! transaction HLC: the whole closure is one transaction group for sync.
//! Tables ending in `_no_sync` pass through the transformer untouched, so the
//! same call writes synced and device-local tables.
//!
//! [`Database::write_guarded`] uses the same transaction with a consumer
//! [`SqlGuard`] around each statement; see [`super::guard`] and, for schema
//! changes, [`super::schema`]. The read path lives in [`super::read`].

use crate::crdt::sign::commit::sign_pending;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, TransactionBehavior};
use sqlparser::ast::{ObjectType, Statement, TableFactor, TableObject};

use super::guard::{
    run_guarded, statement_error, GuardScope, GuardedWriteOptions, QueryRows, SqlGuard,
};
use super::read::query_rows;
use super::schema::{self, SchemaChange};
use super::Database;
use crate::crdt::cleanup::{foreign_key_check, foreign_key_violations};
use crate::crdt::columns::HLC_TIMESTAMP_COLUMN;
use crate::crdt::hlc::HlcService;
use crate::db::core::execute::{assigned_columns, parse_crdt_write, transform_write};
use crate::db::core::strip_main_schema_prefix;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// One SQLite transaction on the CRDT write path, created by
/// [`Database::write`] or [`Database::write_guarded`].
///
/// Writes are counted against [`Database::max_transaction_bytes`]: the
/// serialized size of all parameters of all writes in the transaction. The
/// write that would cross the limit fails with
/// [`DatabaseError::TransactionTooLarge`] before it runs.
///
/// Once SQLite has rolled the transaction back — after an interrupt or a
/// failure it cannot recover from — every further call and the commit fail
/// with [`DatabaseError::TransactionAborted`].
pub struct CrdtTransaction<'a> {
    tx: Transaction<'a>,
    signing: &'a crate::db::connection_context::ConnectionContext,
    signature_provider: &'a dyn crate::signature::SignatureProvider,
    hlc: &'a HlcService,
    written_bytes: usize,
    max_bytes: usize,
    guard: Option<&'a SqlGuard>,
    options: GuardedWriteOptions,
    aborted: Option<String>,
}

/// The SQL to run for one statement, the schema change it makes and
/// whether it drops a table.
struct PreparedStatement {
    sql: String,
    schema: Option<SchemaChange>,
    drops_table: bool,
}

impl CrdtTransaction<'_> {
    /// Runs one statement. Writes are stamped with the transaction HLC.
    pub fn execute(&mut self, sql: &str, params: &[&dyn ToSql]) -> Result<usize> {
        self.run(sql, params, |conn, sql| conn.execute(sql, params))
    }

    /// Runs one statement and maps every returned row: a `SELECT`, or a
    /// write with `RETURNING`.
    pub fn query_map<T, F>(&mut self, sql: &str, params: &[&dyn ToSql], f: F) -> Result<Vec<T>>
    where
        F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
    {
        Ok(self.query_with_columns(sql, params, f)?.rows)
    }

    /// Like [`Self::query_map`], with the column names, which are also
    /// present when no row comes back.
    pub fn query_with_columns<T, F>(
        &mut self,
        sql: &str,
        params: &[&dyn ToSql],
        f: F,
    ) -> Result<QueryRows<T>>
    where
        F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
    {
        self.run(sql, params, |conn, sql| query_rows(conn, sql, params, f))
    }

    /// Like [`Self::query_map`] for at most one row; `None` when there is
    /// none.
    pub fn query_row<T, F>(&mut self, sql: &str, params: &[&dyn ToSql], f: F) -> Result<Option<T>>
    where
        F: FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    {
        self.run(sql, params, |conn, sql| {
            conn.query_row(sql, params, f).optional()
        })
    }

    /// The rowid of the last row inserted by this connection
    /// (`last_insert_rowid()`), read in this transaction.
    pub fn last_insert_rowid(&self) -> i64 {
        self.tx.last_insert_rowid()
    }

    /// Copies rows for a table rebuild in schema mode: `sql` is `INSERT INTO
    /// T (cols) SELECT exprs FROM S` (one source table, no joins, no
    /// wildcard, no `ON CONFLICT` or `RETURNING`). When both tables carry
    /// CRDT columns, those columns are copied unchanged and the triggers are
    /// off during the copy, so no row is stamped anew and nothing is marked
    /// dirty. Tables without CRDT columns are copied as written.
    ///
    /// Fails with [`DatabaseError::UnsupportedStatement`] outside
    /// [`GuardedWriteOptions::schema_mode`] or for any other shape.
    pub fn copy_rows_verbatim(&mut self, sql: &str, params: &[&dyn ToSql]) -> Result<usize> {
        self.ensure_open()?;
        let guard = match self.guard {
            Some(guard) if self.options.schema_mode => guard,
            _ => {
                return Err(DatabaseError::UnsupportedStatement {
                    sql: sql.to_string(),
                    reason: "copy_rows_verbatim needs a guarded write in schema mode".to_string(),
                }
                .into())
            }
        };
        let mut statement = parse_crdt_write(sql)?;
        schema::rewrite_rebuild_copy(&self.tx, &mut statement)?;
        self.charge(params)?;
        let sql = strip_main_schema_prefix(&statement.to_string());

        let previous = schema::begin_verbatim_copy(&self.tx)?;
        let (result, interrupted) = run_guarded(&self.tx, guard, GuardScope::Write, || {
            self.tx.execute(&sql, params)
        })
        .map_err(DatabaseError::from)
        .inspect_err(|_| schema::rollback(&self.tx))?;
        let copied = self
            .finish(&sql, result, interrupted)
            .and_then(|copied| schema::end_verbatim_copy(&self.tx, &previous).map(|_| copied));
        copied.inspect_err(|_| schema::rollback(&self.tx))
    }

    /// Prepares `sql`, runs it through `exec` — inside the guard window when
    /// there is a guard — and keeps the triggers in step with a schema
    /// change.
    fn run<T>(
        &mut self,
        sql: &str,
        params: &[&dyn ToSql],
        exec: impl FnOnce(&Connection, &str) -> rusqlite::Result<T>,
    ) -> Result<T> {
        self.ensure_open()?;
        let prepared = self.prepare(sql, params)?;
        if let Some(change) = &prepared.schema {
            schema::begin(&self.tx, change)?;
        }
        // A schema statement can rename a pending table: it keeps a whole
        // copy. Any other statement notes only what it stamps (spec 006).
        let signing_before = match &prepared.schema {
            Some(_) => Some(self.signing.snapshot_signing()),
            None => {
                self.signing.begin_statement_signing();
                None
            }
        };
        let result = match self.guard {
            None => {
                let result = exec(&self.tx, &prepared.sql);
                self.finish(&prepared.sql, result, false)
            }
            Some(guard) => {
                let outcome = run_guarded(&self.tx, guard, GuardScope::Write, || {
                    exec(&self.tx, &prepared.sql)
                });
                outcome
                    .map_err(|source| DatabaseError::from(source).into())
                    .and_then(|(result, interrupted)| {
                        self.finish(&prepared.sql, result, interrupted)
                    })
            }
        };
        let Some(change) = &prepared.schema else {
            // Only a dropped table leaves pending columns without a row to
            // sign; looking for one after every statement would make a bulk
            // write quadratic.
            if result.is_err() {
                self.signing.undo_statement_signing();
                return result;
            }
            self.signing.end_statement_signing();
            if prepared.drops_table {
                self.signing.remove_pending_for_missing_tables(&self.tx)?;
            }
            return result;
        };
        let result = result.and_then(|value| {
            schema::complete(&self.tx, change)?;
            if let SchemaChange::Altered {
                table,
                renamed_columns,
                ..
            } = change
            {
                for (old, new) in renamed_columns {
                    self.signing.rename_pending_column(table, old, new);
                }
            }
            if let SchemaChange::Altered {
                table,
                renamed_to: Some(new_table),
                ..
            } = change
            {
                self.signing.rename_pending_table(table, new_table);
                super::sign_upgrade::resign_table_identity(
                    &self.tx,
                    new_table,
                    self.hlc,
                    self.signature_provider,
                )?;
            }
            schema::release(&self.tx)?;
            Ok(value)
        });
        if result.is_err() {
            schema::rollback(&self.tx);
            if let Some(before) = signing_before {
                self.signing.restore_signing(before);
            }
            self.note_rollback();
        }
        result
    }

    /// Parses `sql`, rejects writes to CRDT meta columns, and for a write
    /// charges its parameters against the size limit and stamps the HLC.
    /// Returns the SQL to run and the schema change it makes.
    fn prepare(&mut self, sql: &str, params: &[&dyn ToSql]) -> Result<PreparedStatement> {
        let mut statement = parse_crdt_write(sql)?;
        if matches!(statement, Statement::Query(_)) {
            return Ok(PreparedStatement {
                sql: sql.to_string(),
                schema: None,
                drops_table: false,
            });
        }
        let drops_table = matches!(
            statement,
            Statement::Drop {
                object_type: ObjectType::Table,
                ..
            }
        );
        reject_primary_key_update(&self.tx, &statement)?;
        self.charge(params)?;
        schema::check_alter(&statement)?;
        if self.options.local && !schema::transforms_in_local_mode(&self.tx, &statement)? {
            return Ok(PreparedStatement {
                sql: strip_main_schema_prefix(&statement.to_string()),
                schema: None,
                drops_table,
            });
        }
        let (_hlc, sql, changed) = transform_write(&self.tx, self.hlc, &mut statement)?;
        let mut schema = changed.and_then(|table| SchemaChange::of(&statement, table));
        if let Some(change) = &mut schema {
            change.resolve_stored_names(&self.tx)?;
        }
        Ok(PreparedStatement {
            sql,
            schema,
            drops_table,
        })
    }

    /// Turns the result of the caller's statement into the crate's result:
    /// an interrupt aborts the transaction, and a failure after which SQLite
    /// rolled the transaction back marks it aborted.
    fn finish<T>(
        &mut self,
        sql: &str,
        result: rusqlite::Result<T>,
        interrupted: bool,
    ) -> Result<T> {
        if interrupted {
            self.aborted = Some("the progress callback interrupted a statement".to_string());
            return Err(DatabaseError::SqlGuardInterrupted {
                sql: sql.to_string(),
            }
            .into());
        }
        match result {
            Ok(value) => Ok(value),
            Err(source) => {
                self.note_rollback();
                Err(statement_error(sql, source).into())
            }
        }
    }

    /// Marks the transaction aborted when SQLite has already rolled it back.
    fn note_rollback(&mut self) {
        if self.aborted.is_none() && self.tx.is_autocommit() {
            self.aborted = Some("SQLite rolled the transaction back".to_string());
        }
    }

    fn ensure_open(&self) -> Result<()> {
        match &self.aborted {
            Some(reason) => Err(DatabaseError::TransactionAborted {
                reason: reason.clone(),
            }
            .into()),
            None => Ok(()),
        }
    }

    /// Adds parameter sizes to the transaction's cumulative byte count using
    /// saturating arithmetic. Returns an error if conversion fails or the
    /// updated count exceeds the limit; bytes already charged remain counted.
    fn charge(&mut self, params: &[&dyn ToSql]) -> Result<()> {
        let bytes = serialized_parameter_bytes(params).map_err(DatabaseError::from)?;
        self.written_bytes = self.written_bytes.saturating_add(bytes);
        if self.written_bytes > self.max_bytes {
            return Err(DatabaseError::TransactionTooLarge {
                bytes: self.written_bytes,
                limit: self.max_bytes,
            }
            .into());
        }
        Ok(())
    }
}

impl Database {
    /// Runs `f` in one `IMMEDIATE` transaction on the CRDT write path and
    /// commits when it returns `Ok`. On `Err` or a panic the transaction
    /// rolls back and nothing is written.
    pub fn write<R>(&self, f: impl FnOnce(&mut CrdtTransaction<'_>) -> Result<R>) -> Result<R> {
        self.with_locked_conn(|conn| self.run_write(conn, None, GuardedWriteOptions::default(), f))
    }

    /// The write-size limit per transaction from
    /// [`super::DatabaseConfig::max_transaction_bytes`].
    pub fn max_transaction_bytes(&self) -> usize {
        self.inner.max_transaction_bytes
    }

    /// The upper bound for one value or row, see
    /// [`super::DatabaseConfig::max_value_bytes`].
    pub fn max_value_bytes(&self) -> usize {
        self.inner.max_value_bytes
    }

    /// The transaction behind [`Self::write`] and [`Self::write_guarded_with`]:
    /// the caller holds the connection lock; in schema mode foreign keys are
    /// already off.
    pub(super) fn run_write<R>(
        &self,
        conn: &mut Connection,
        guard: Option<&SqlGuard>,
        options: GuardedWriteOptions,
        f: impl FnOnce(&mut CrdtTransaction<'_>) -> Result<R>,
    ) -> Result<R> {
        // The triggers record what they stamp; it is signed below, before
        // COMMIT (spec 003).
        let _signing = self.inner.context.defer_signing();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DatabaseError::from)?;
        let orphans_before = if options.schema_mode {
            Some(foreign_key_violations(&tx)?)
        } else {
            None
        };
        let mut crdt_tx = CrdtTransaction {
            tx,
            signing: &self.inner.context,
            signature_provider: self.inner.signature_provider.as_ref(),
            hlc: &self.inner.hlc,
            written_bytes: 0,
            max_bytes: self.inner.max_transaction_bytes,
            guard,
            options,
            aborted: None,
        };
        let value = f(&mut crdt_tx)?;
        crdt_tx.ensure_open()?;
        if let Some(before) = &orphans_before {
            foreign_key_check(&crdt_tx.tx, before)?;
        }
        sign_pending(
            &crdt_tx.tx,
            &self.inner.context,
            self.inner.signature_provider.as_ref(),
        )?;
        crdt_tx.tx.commit().map_err(DatabaseError::from)?;
        Ok(value)
    }
}

/// The canonical byte accounting for [`crate::DatabaseConfig::max_transaction_bytes`]:
/// the sum of the stored sizes of all bind parameters — text and BLOB length,
/// 8 bytes for an integer or real, 0 for NULL. SQL text, column names and HLC
/// metadata do not count. A consumer that applies a transaction group from
/// elsewhere measures it with the same function, so local writes and
/// received groups are checked against the same size. Output that cannot be
/// measured counts as over any limit.
pub fn serialized_parameter_bytes(params: &[&dyn ToSql]) -> rusqlite::Result<usize> {
    params.iter().try_fold(0usize, |total, param| {
        Ok(total.saturating_add(param_bytes(*param)?))
    })
}

fn param_bytes(param: &dyn ToSql) -> rusqlite::Result<usize> {
    Ok(match param.to_sql()? {
        ToSqlOutput::Borrowed(value) => value_bytes(value),
        ToSqlOutput::Owned(value) => value_bytes(ValueRef::from(&value)),
        _ => usize::MAX,
    })
}

/// Returns the payload size used for transaction accounting: zero for NULL,
/// eight bytes for numbers, and the byte length for text and BLOB values.
fn value_bytes(value: ValueRef<'_>) -> usize {
    match value {
        ValueRef::Null => 0,
        ValueRef::Integer(_) | ValueRef::Real(_) => 8,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.len(),
    }
}

/// An UPDATE (or an `ON CONFLICT DO UPDATE`) of a primary-key column of a
/// synced table is not a rename: the peers key every column HLC and the
/// delete log by the old key, so the row would fork. Use DELETE and INSERT
/// instead. `rowid`, `oid` and `_rowid_` count as the key unless a real
/// column carries that name: on a table whose key is an INTEGER PRIMARY KEY
/// they are that key.
fn reject_primary_key_update(tx: &Transaction<'_>, statement: &Statement) -> Result<()> {
    let name = match statement {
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
    Ok(())
}
