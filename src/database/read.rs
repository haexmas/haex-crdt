//! Read path on [`Database`].
//!
//! [`Database::read`] runs a closure on a restricted query view while
//! `PRAGMA query_only` and a SQLite authorizer prevent writes around the
//! transformer. [`Database::read_guarded`] uses the same view with a consumer
//! [`SqlGuard`] around each statement; see [`super::guard`].

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::{Connection, Params, Row};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use super::guard::{
    install_read_only, run_guarded, statement_error, GuardScope, QueryRows, SqlGuard,
};
use super::Database;
use crate::db::error::DatabaseError;
use crate::error::Result;

/// Read-only view of the database connection passed to [`Database::read`]
/// and [`Database::read_guarded`].
///
/// The view exposes query operations only. The underlying connection also has
/// a SQLite authorizer installed while the callback runs, so SQL that attempts
/// to write, change pragmas, or alter transaction state is rejected.
pub struct ReadOnlyConnection<'c> {
    conn: &'c Connection,
    guard: Option<&'c SqlGuard>,
}

impl ReadOnlyConnection<'_> {
    /// Runs a query expected to return one row.
    pub fn query_row<T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<T>
    where
        P: Params,
        F: FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    {
        self.guarded(|| self.conn.query_row(sql, params, f))
    }

    /// Runs a query and maps every returned row.
    pub fn query_map<T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<Vec<T>>
    where
        P: Params,
        F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
    {
        self.guarded(|| Ok(query_rows(self.conn, sql, params, f)?.rows))
    }

    /// Like [`Self::query_map`], with the column names (also when no row
    /// comes back) and typed errors: [`DatabaseError::SqlGuardDenied`],
    /// [`DatabaseError::SqlGuardInterrupted`],
    /// [`DatabaseError::MultipleStatements`].
    pub fn query_with_columns<T, P, F>(&self, sql: &str, params: P, f: F) -> Result<QueryRows<T>>
    where
        P: Params,
        F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
    {
        let run = || query_rows(self.conn, sql, params, f);
        let result = match self.guard {
            None => run(),
            Some(guard) => {
                let (result, interrupted) = run_guarded(self.conn, guard, GuardScope::Read, run)
                    .map_err(DatabaseError::from)?;
                if interrupted {
                    return Err(DatabaseError::SqlGuardInterrupted {
                        sql: sql.to_string(),
                    }
                    .into());
                }
                result
            }
        };
        Ok(result.map_err(|source| statement_error(sql, source))?)
    }

    /// Runs `run` inside the guard window of [`Database::read_guarded`], or
    /// directly under [`Database::read`].
    fn guarded<T>(&self, run: impl FnOnce() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let Some(guard) = self.guard else {
            return run();
        };
        run_guarded(self.conn, guard, GuardScope::Read, run).and_then(|(result, _)| result)
    }
}

impl Database {
    /// Runs `f` on a read-only view of the connection. SQL writes, PRAGMA
    /// changes, and transaction control inside `f` are rejected.
    pub fn read<R>(&self, f: impl FnOnce(&ReadOnlyConnection<'_>) -> Result<R>) -> Result<R> {
        self.run_read(None, f)
    }

    /// The read view behind [`Self::read`] and [`Self::read_guarded`].
    pub(super) fn run_read<R>(
        &self,
        guard: Option<&SqlGuard>,
        f: impl FnOnce(&ReadOnlyConnection<'_>) -> Result<R>,
    ) -> Result<R> {
        self.with_locked_conn(|conn| {
            let query_only = QueryOnly::enable(conn)?;
            let result = {
                let read_only = match ReadOnlyConnection::enable(conn, guard) {
                    Ok(read_only) => read_only,
                    Err(error) => {
                        drop(query_only);
                        return Err(error);
                    }
                };
                catch_unwind(AssertUnwindSafe(|| f(&read_only)))
            };
            let _ = conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            drop(query_only);
            match result {
                Ok(result) => result,
                Err(payload) => resume_unwind(payload),
            }
        })
    }
}

/// Prepares `sql` through the connection's statement cache and maps every
/// row, keeping the column names as the statement reports them after it
/// ran.
pub(super) fn query_rows<T, P, F>(
    conn: &Connection,
    sql: &str,
    params: P,
    f: F,
) -> rusqlite::Result<QueryRows<T>>
where
    P: Params,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
{
    let mut statement = conn.prepare_cached(sql)?;
    let rows = statement
        .query_map(params, f)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    // Read after stepping: a cached statement whose schema changed is
    // compiled again by its first step, and only then reports its current
    // columns.
    let columns = statement
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    Ok(QueryRows { columns, rows })
}

/// Holds `PRAGMA query_only` on for its lifetime.
struct QueryOnly<'c>(&'c Connection);

impl<'c> QueryOnly<'c> {
    /// Enables `PRAGMA query_only` and returns a guard that disables it on drop.
    /// Returns an error if SQLite cannot enable the pragma.
    fn enable(conn: &'c Connection) -> Result<Self> {
        conn.pragma_update(None, "query_only", true)
            .map_err(DatabaseError::from)?;
        Ok(QueryOnly(conn))
    }
}

impl<'c> ReadOnlyConnection<'c> {
    fn enable(conn: &'c Connection, guard: Option<&'c SqlGuard>) -> Result<Self> {
        install_read_only(conn).map_err(DatabaseError::from)?;
        Ok(ReadOnlyConnection { conn, guard })
    }
}

impl Drop for QueryOnly<'_> {
    /// Attempts to disable `PRAGMA query_only`, ignoring reset errors because
    /// `Drop` cannot return them. A failed reset leaves the connection read-only.
    fn drop(&mut self) {
        // Drop cannot report the error. If resetting fails the connection
        // stays read-only, so later writes fail loudly rather than silently.
        let _ = self.0.pragma_update(None, "query_only", false);
    }
}
