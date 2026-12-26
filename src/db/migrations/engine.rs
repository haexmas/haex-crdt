//! Two-journal migration engine (see plan §4.3).
//!
//! Every open reconciles two journals against two independent sources:
//! - [`TABLE_CRDT_MIGRATIONS`] against [`CRATE_MIGRATIONS`]
//! - [`TABLE_APP_MIGRATIONS`] against the consumer's [`MigrationSource`]
//!
//! Reconciliation runs each source independently and never crosses over:
//! a crate-owned entry can never be reported as missing from the consumer
//! source (or vice versa) — the [`MigrationJournal`] discriminant on
//! [`Error::MigrationMissingFromSource`] makes that unambiguous.
//!
//! # Guarantees
//! - Each migration applies in its own `IMMEDIATE` transaction so a partial
//!   failure never leaves the DB half-migrated. A migration statement that
//!   begins, commits or rolls back a transaction is refused.
//! - Foreign keys are off while a migration runs and `PRAGMA
//!   foreign_key_check` runs before its commit; it fails the migration on
//!   rows the migration left without a parent, not on rows that were
//!   orphaned before it ran. A `PRAGMA foreign_keys`
//!   inside the migration is a no-op within the transaction, so without this
//!   Drizzle's table rebuild (`DROP TABLE` of a parent) would cascade into
//!   child tables, and their delete triggers would sync those cascaded
//!   deletes to every peer.
//! - Content drift on any journaled entry aborts open with
//!   [`Error::MigrationContentDrift`], except when its consumer migration
//!   source explicitly accepts the stored digest as historical compatible
//!   content. The engine never re-runs an accepted migration.
//! - Consumer-owned migrations pass through [`CrdtTransformer`] so
//!   `CREATE TABLE` statements gain the three CRDT metadata columns.
//!   Crate-owned migrations skip the transformer — their SQL is authored
//!   here and carries the columns it needs verbatim.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::crdt::cleanup::{foreign_key_check, foreign_key_violations, with_fk_disabled};
use crate::crdt::migration_clock;
use crate::crdt::transformer::CrdtTransformer;
use crate::crdt::trigger::{check_primary_key, get_table_schema};
use crate::database::schema::{
    column_changes_in, restore_triggers, retire_deletes, run_column_changes, synced_table_columns,
    ColumnChange, SyncedColumns,
};
use crate::db::core::parsing::bare_words;
use crate::db::core::DRIZZLE_STATEMENT_BREAKPOINT;
use crate::db::error::DatabaseError;
use crate::db::init::discover_crdt_tables;
use crate::error::{Error, MigrationJournal, Result};
use crate::migration::{MigrationName, MigrationSource};
use crate::table_names::{TABLE_APP_MIGRATIONS, TABLE_CRDT_MIGRATIONS};

use super::bootstrap::CRATE_MIGRATIONS;
use super::compat::{prepare_legacy_schema, record_legacy_bootstrap};

/// Outcome of a [`run_migrations`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Crate-owned CRDT bookkeeping migrations applied on this call.
    pub crate_applied: usize,
    /// Consumer-owned schema migrations applied on this call.
    pub consumer_applied: usize,
    /// The retry of held remote changes that ran after the migrations, when
    /// any were held (spec 002): what it applied, discarded and still
    /// holds, or its error as text. Filled by
    /// [`crate::Database::apply_migrations`]; `None` from [`run_migrations`].
    pub retry: Option<std::result::Result<crate::crdt::hold::GroupOutcome, String>>,
}

/// Reconciles both journals against their sources and applies any pending
/// migrations in order (crate-owned first, then consumer-owned).
///
/// Behavior:
/// - Creates both journal tables via `CREATE TABLE IF NOT EXISTS` if absent.
/// - Aborts with [`Error::MigrationMissingFromSource`] if a name in either
///   journal is not returned by its own source. The `journal` field
///   distinguishes the two cases.
/// - Aborts with [`Error::MigrationContentDrift`] if any journaled entry's
///   current source content produces a different SHA-256 digest than the one
///   stored when it was applied, unless the consumer source lists the stored
///   one in [`MigrationSource::accepted_historical_digests`]; that migration
///   is skipped.
/// - Otherwise applies pending migrations one at a time, each in its own
///   transaction. Returns a [`MigrationReport`] with the counts.
pub fn run_migrations(
    conn: &mut Connection,
    consumer_source: &dyn MigrationSource,
) -> Result<MigrationReport> {
    run_migrations_with(
        conn,
        consumer_source,
        &MigrationHooks {
            changed: &|_| {},
            before_commit: &|_, _, _| Ok(()),
        },
    )
}

/// What runs inside each migration's transaction just before it commits,
/// given the columns the migration renamed or dropped in synced tables:
/// the columns it added get their baseline, and
/// [`crate::Database::apply_migrations`] signs what the migration stamped.
/// The flag tells whether it is the last pending migration of the consumer.
pub(crate) type BeforeCommit<'a> =
    dyn Fn(&Transaction<'_>, &[ColumnChange], bool) -> Result<()> + 'a;

/// What [`run_migrations_with`] calls while it applies migrations.
pub(crate) struct MigrationHooks<'a> {
    /// Right after a statement renamed or dropped a column of a synced table
    /// and its records followed, before the next statement runs: the columns
    /// pending signature follow at the point it happened.
    pub changed: &'a dyn Fn(&ColumnChange),
    pub before_commit: &'a BeforeCommit<'a>,
}

/// [`run_migrations`] with `hooks` called while every migration runs.
pub(crate) fn run_migrations_with(
    conn: &mut Connection,
    consumer_source: &dyn MigrationSource,
    hooks: &MigrationHooks<'_>,
) -> Result<MigrationReport> {
    let legacy_bootstrap_present = prepare_legacy_schema(conn)?;
    ensure_journal_tables(conn)?;
    if legacy_bootstrap_present {
        record_legacy_bootstrap(conn)?;
    }

    let crate_applied = reconcile_and_apply(
        conn,
        MigrationJournal::CrateOwned,
        TABLE_CRDT_MIGRATIONS,
        &crate_migration_names(),
        &|name| load_crate_migration(name),
        &|_| Vec::new(),
        /* transform_ddl = */ false,
        hooks,
    )?;

    let consumer_applied = reconcile_and_apply(
        conn,
        MigrationJournal::ConsumerOwned,
        TABLE_APP_MIGRATIONS,
        &consumer_source.list_migrations()?,
        &|name| consumer_source.load_migration(name),
        &|name| consumer_source.accepted_historical_digests(name),
        /* transform_ddl = */ true,
        hooks,
    )?;

    Ok(MigrationReport {
        crate_applied,
        consumer_applied,
        retry: None,
    })
}

fn crate_migration_names() -> Vec<MigrationName> {
    CRATE_MIGRATIONS
        .iter()
        .map(|(name, _)| MigrationName::from(*name))
        .collect()
}

fn load_crate_migration(name: &MigrationName) -> Result<String> {
    CRATE_MIGRATIONS
        .iter()
        .find(|(n, _)| *n == name.as_str())
        .map(|(_, content)| (*content).to_string())
        .ok_or_else(|| Error::MigrationMissingFromSource {
            journal: MigrationJournal::CrateOwned,
            name: name.as_str().to_string(),
        })
}

fn ensure_journal_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {TABLE_CRDT_MIGRATIONS} (
             migration_name TEXT PRIMARY KEY NOT NULL,
             sha256_digest TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT (datetime('now'))
         );
         CREATE TABLE IF NOT EXISTS {TABLE_APP_MIGRATIONS} (
             migration_name TEXT PRIMARY KEY NOT NULL,
             sha256_digest TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT (datetime('now'))
         );"
    ))?;
    Ok(())
}

type Loader<'a> = dyn Fn(&MigrationName) -> Result<String> + 'a;

#[allow(clippy::too_many_arguments)] // Source policy, digest compatibility and hooks stay explicit.
fn reconcile_and_apply(
    conn: &mut Connection,
    journal: MigrationJournal,
    journal_table: &str,
    source_list: &[MigrationName],
    load: &Loader<'_>,
    accepted_historical_digests: &dyn Fn(&MigrationName) -> Vec<String>,
    transform_ddl: bool,
    hooks: &MigrationHooks<'_>,
) -> Result<usize> {
    let journaled = read_journal(conn, journal_table)?;

    for (name, stored_digest) in &journaled {
        let source_name = MigrationName::from(name.as_str());
        if !source_list.contains(&source_name) {
            return Err(Error::MigrationMissingFromSource {
                journal,
                name: name.clone(),
            });
        }
        let content = load(&source_name)?;
        let current = sha256_hex(content.as_bytes());
        if &current != stored_digest
            && !accepted_historical_digests(&source_name).contains(stored_digest)
        {
            return Err(Error::MigrationContentDrift {
                name: name.clone(),
                expected: stored_digest.clone(),
                found: current,
            });
        }
    }

    let last_pending = source_list
        .iter()
        .rfind(|name| !journaled.iter().any(|(done, _)| done == name.as_str()));
    let mut applied = 0usize;
    for name in source_list {
        let content = load(name)?;
        if apply_single_migration(
            conn,
            journal_table,
            name,
            &content,
            &accepted_historical_digests(name),
            transform_ddl,
            journal == MigrationJournal::ConsumerOwned && last_pending == Some(name),
            hooks,
        )? {
            applied += 1;
        }
    }

    Ok(applied)
}

fn read_journal(conn: &Connection, journal_table: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT migration_name, sha256_digest FROM {journal_table} ORDER BY migration_name ASC"
    ))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)] // Passed on to the transaction as they are.
fn apply_single_migration(
    conn: &mut Connection,
    journal_table: &str,
    name: &MigrationName,
    content: &str,
    accepted_historical_digests: &[String],
    transform_ddl: bool,
    last: bool,
    hooks: &MigrationHooks<'_>,
) -> Result<bool> {
    with_fk_disabled(conn, |conn| {
        apply_single_migration_tx(
            conn,
            journal_table,
            name,
            content,
            accepted_historical_digests,
            transform_ddl,
            last,
            hooks,
        )
    })
}

#[allow(clippy::too_many_arguments)] // The journal entry and the hooks need each of them.
fn apply_single_migration_tx(
    conn: &mut Connection,
    journal_table: &str,
    name: &MigrationName,
    content: &str,
    accepted_historical_digests: &[String],
    transform_ddl: bool,
    last: bool,
    hooks: &MigrationHooks<'_>,
) -> Result<bool> {
    let digest = sha256_hex(content.as_bytes());
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let existing_digest = tx
        .query_row(
            &format!("SELECT sha256_digest FROM {journal_table} WHERE migration_name = ?1"),
            params![name.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    match existing_digest {
        Some(stored_digest)
            if stored_digest == digest || accepted_historical_digests.contains(&stored_digest) =>
        {
            tx.commit()?;
            return Ok(false);
        }
        Some(stored_digest) => {
            return Err(Error::MigrationContentDrift {
                name: name.as_str().to_string(),
                expected: stored_digest,
                found: digest,
            });
        }
        None => {}
    }

    let orphans_before = foreign_key_violations(&tx)?;
    let changes = execute_statements(&tx, content, transform_ddl, hooks)?;
    if transform_ddl {
        migration_clock::end(&tx)?;
    }
    foreign_key_check(&tx, &orphans_before)?;
    tx.execute(
        &format!("INSERT INTO {journal_table} (migration_name, sha256_digest) VALUES (?1, ?2)"),
        params![name.as_str(), digest],
    )?;
    (hooks.before_commit)(&tx, &changes, last)?;
    tx.commit()?;
    Ok(true)
}

/// Runs a migration's statements; returns the columns a consumer migration
/// renamed or dropped in synced tables. Around each such statement its records
/// and triggers follow, and `hooks.changed` runs (spec 007).
fn execute_statements(
    tx: &Transaction<'_>,
    content: &str,
    transform_ddl: bool,
    hooks: &MigrationHooks<'_>,
) -> Result<Vec<ColumnChange>> {
    let transformer = if transform_ddl {
        Some(CrdtTransformer::new())
    } else {
        None
    };
    // Only a table rename asks for it, and reading every table's columns in
    // each migration makes opening a new store slow.
    let previous = if content.to_ascii_uppercase().contains("RENAME") {
        synced_table_columns(tx)?
    } else {
        SyncedColumns::new()
    };
    let mut changes = Vec::new();
    // Delete triggers of the tables whose other triggers wait.
    let mut waiting: Vec<String> = Vec::new();
    let mut any_waited = false;
    for statement in content
        .split(DRIZZLE_STATEMENT_BREAKPOINT)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let words = bare_words(statement);
        if words.as_deref().is_some_and(ends_transaction) {
            return Err(DatabaseError::UnsupportedStatement {
                reason: "a migration runs inside a transaction the crate owns; it cannot \
                         begin, commit or roll back one"
                    .to_string(),
                sql: statement.to_string(),
            }
            .into());
        }
        // A rename's or drop's pending columns followed at once; rolling back
        // to a savepoint would undo the change but not those. A statement that
        // does not tokenize could be such a rollback.
        let recorded = |change: &ColumnChange| !matches!(change, ColumnChange::Added { .. });
        if changes.iter().any(recorded) && words.as_deref().is_none_or(rolls_back_to_savepoint) {
            return Err(DatabaseError::UnsupportedStatement {
                reason: "a migration that renamed or dropped a column of a synced table cannot \
                         roll back to a savepoint afterwards, nor run a statement the crate cannot read; \
                         split it into two migrations"
                    .to_string(),
                sql: statement.to_string(),
            }
            .into());
        }
        let sql = match &transformer {
            Some(t) => match t.transform_ddl_statement(statement) {
                Ok(sql) => sql,
                // sqlparser does not understand every statement SQLite runs,
                // so others pass through as written. A CREATE TABLE it cannot
                // parse would silently lose its CRDT columns and never sync.
                Err(DatabaseError::ParseError { .. })
                    if !creates_table(statement, words.as_deref()) =>
                {
                    statement.to_string()
                }
                Err(error) => return Err(error.into()),
            },
            None => statement.to_string(),
        };
        let here = match &transformer {
            Some(_) => column_changes_in(tx, &sql)?,
            None => Vec::new(),
        };
        if transform_ddl && words.as_deref().is_none_or(may_write_rows) {
            migration_clock::begin(tx)?;
        }
        for change in &here {
            if let ColumnChange::TableRenamed { from, to } = change {
                retire_deletes(tx, &previous, &changes, from, to)?;
            }
        }
        let new = run_column_changes(tx, &sql, &here)?;
        for delete_trigger in std::mem::take(&mut waiting) {
            waiting.extend(restore_triggers(tx, delete_trigger)?);
        }
        any_waited |= new.is_some();
        waiting.extend(new);
        here.iter().for_each(hooks.changed);
        changes.extend(here);
    }
    // Every table, so that the check does not depend on a trigger still there.
    if any_waited {
        for table in discover_crdt_tables(tx)? {
            let columns = get_table_schema(tx, &table).map_err(DatabaseError::from)?;
            check_primary_key(tx, &table, &columns).map_err(DatabaseError::from)?;
        }
    }
    Ok(changes)
}

/// Whether a statement is a `CREATE TABLE`, read from its [`bare_words`]
/// (so a leading comment does not hide it) or, when it does not tokenize,
/// from its first two whitespace-separated words.
fn creates_table(statement: &str, words: Option<&[String]>) -> bool {
    match words {
        Some(words) => words.iter().take(2).eq(["CREATE", "TABLE"]),
        None => statement
            .split_whitespace()
            .take(2)
            .map(str::to_ascii_uppercase)
            .eq(["CREATE", "TABLE"]),
    }
}

/// Whether a statement, given by its [`bare_words`], begins, commits or
/// rolls back a transaction. Committing would persist the migration's
/// effects before the foreign-key check and the journal entry. A savepoint
/// and `ROLLBACK TO` stay inside the transaction and are allowed.
fn ends_transaction(words: &[String]) -> bool {
    match words.first().map(String::as_str) {
        Some("BEGIN" | "COMMIT" | "END") => true,
        Some("ROLLBACK") => !words.iter().any(|word| word == "TO"),
        _ => false,
    }
}

/// Whether a statement, given by its [`bare_words`], may write rows of an
/// existing table: any but one that changes the schema.
fn may_write_rows(words: &[String]) -> bool {
    let first = words.first().map(String::as_str);
    !matches!(first, Some("CREATE" | "ALTER" | "DROP" | "PRAGMA"))
}

/// Whether a statement, given by its [`bare_words`], is `ROLLBACK TO` a
/// savepoint.
fn rolls_back_to_savepoint(words: &[String]) -> bool {
    words.first().is_some_and(|word| word == "ROLLBACK") && words.iter().any(|word| word == "TO")
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut s = String::with_capacity(out.len() * 2);
    for byte in out {
        use std::fmt::Write as _;
        let _ = write!(s, "{byte:02x}");
    }
    s
}
