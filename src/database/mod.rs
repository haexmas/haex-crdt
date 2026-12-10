//! Public `Database` facade (plan §6).
//!
//! [`Database`] ties together the crate's consumer-owned seams
//! (`DatabaseBootstrap`, `SignatureProvider`, `MigrationSource`, plus the
//! SQLCipher key) and exposes the CRDT operations as method calls. Consumers
//! do not need to touch the internal helpers unless they explicitly opt into
//! `with_connection` (see the crate `raw-connection` feature).
//!
//! # Usage scope
//!
//! One [`Database`] handle owns exactly one [`rusqlite::Connection`] behind
//! an internal `Mutex`. The intended shape is **one `Database` per DB file
//! per process**, shared across threads and async tasks via
//! [`Database::clone`] — the internal `Arc` makes clones cheap, and every
//! clone routes through the same lock.
//!
//! Opening the same DB file from **two processes** is rejected. As the very
//! first step of [`Database::open`], the fs2-backed [`crate::DatabaseLock`]
//! acquires an exclusive advisory lock on `<path>.lock`. A second process
//! (or a second in-process `Database::open` while a live handle still holds
//! the lock) fails immediately with
//! [`crate::db::error::DatabaseError::VaultAlreadyOpenElsewhere`]. Different
//! DB files remain independently openable — the lock only serializes on the
//! same canonicalized path, and the OS releases it automatically on process
//! exit so a crashed process cannot strand a database.
//!
//! # Open lifecycle
//!
//! [`Database::open`] runs, in order:
//! 1. Open the SQLCipher connection (`create_if_missing` decides whether a
//!    missing file is created or errors).
//! 2. Apply crate-owned CRDT bookkeeping migrations, then consumer
//!    migrations (see [`crate::run_migrations`]), each with foreign keys off
//!    and a `PRAGMA foreign_key_check` before its commit.
//! 3. Run the consumer's [`crate::DatabaseBootstrap`] hook inside a fresh
//!    transaction the crate commits on `Ok` or rolls back on `Err`. The
//!    hook returns the device UUID for this open and may write consumer-owned
//!    rows in the same atomic step — for example, a per-installation
//!    device-registry lookup and insert, or minting a vault identity keypair
//!    on Genesis. The crate does not persist or arbitrate the returned UUID.
//! 4. Initialize the HLC service from the persisted timestamp in
//!    `haex_crdt_configs_no_sync` — or seed it on first open — using the
//!    UUID the bootstrap hook returned.
//! 5. Ensure CRDT triggers are at the requested `trigger_version`.
//! 6. Once per store, on the first open with signed changes (0.6): sign
//!    every value the store holds under its HLC, queue it for resend, and
//!    sign the changes of every held group. Resumes per table if
//!    interrupted; an error fails the open.
//! 7. Stamp rows written before the HLC existed — by the bootstrap hook or
//!    a data-seeding migration — with one fresh HLC and a full column-HLC
//!    map, and mark their tables dirty, so they sync like any other row.
//!    The delete-log entries of rows they deleted from a synced table are
//!    stamped the same way. Rows that already carry an HLC are left alone.

pub mod config;
pub mod guard;
mod held;
mod install;
mod read;
pub mod schema;
mod sign_upgrade;
mod stamp;
mod write;

pub use config::{
    DatabaseConfig, InstallCrdtOptions, SqlCipherKey, DEFAULT_TRIGGER_VERSION, MAX_VALUE_BYTES,
};
pub use guard::{GuardedWriteOptions, QueryRows, SqlAuthorizer, SqlGuard, SqlProgress};
pub use held::RetryResult;
pub use read::ReadOnlyConnection;
pub use write::{serialized_parameter_bytes, CrdtTransaction};

use std::cell::RefCell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::{apply_remote_changes_with, ApplyOutcome, SignatureApplyPolicy};
use crate::crdt::cleanup::{cleanup_deleted_rows, CleanupResult, RetentionPolicy};
use crate::crdt::hlc::HlcService;
use crate::crdt::scanner::{
    scan_dirty_tables, scan_table_for_local_changes, ColumnChange, ScanFilters,
};
use crate::crdt::sign::commit::sign_pending;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::open_and_init_db;
use crate::db::error::DatabaseError;
use crate::db::init::{
    ensure_triggers_for_all_tables, ensure_triggers_initialized, refresh_triggers_for_all_tables,
};
use crate::db::lock::{DatabaseLock, DatabaseLockError};
use crate::db::migrations::run_migrations_with;
use crate::db::migrations::{run_migrations, MigrationReport};
use crate::error::{Error, Result};
use crate::signature::{RemoteChanges, SignatureProvider};

/// The public facade — one `Database` per opened SQLCipher database. Cloning
/// shares the underlying connection, so a `Database` handed to multiple threads
/// or long-lived tasks always sees the same locked write path.
#[derive(Clone)]
pub struct Database {
    inner: Arc<DatabaseInner>,
}

struct DatabaseInner {
    conn: Mutex<Connection>,
    context: ConnectionContext,
    hlc: HlcService,
    signature_provider: Arc<dyn SignatureProvider>,
    migration_source: Arc<dyn MigrationSource>,
    device_uuid: Uuid,
    max_transaction_bytes: usize,
    max_value_bytes: usize,
    hold_limits: HoldLimits,
    hold_policy: Arc<dyn HoldPolicy>,
    /// Result of the last automatic retry of held changes.
    last_retry: Mutex<Option<held::RetryResult>>,
    /// Advisory file lock guarding the DB from cross-process concurrent
    /// mounts. Held for the lifetime of every clone of this `Database`;
    /// dropping the last clone releases the OS-level lock via `Drop`.
    /// See [`crate::db::lock`].
    #[allow(dead_code)] // held for its Drop side effect
    lock: DatabaseLock,
}

// Trait re-import to keep the `Arc<dyn ...>` field readable above without a
// full path.
use crate::crdt::hold::retry as hold_retry;
use crate::crdt::hold::{HoldLimits, HoldOptions, HoldPolicy};
use crate::migration::MigrationSource;

impl Database {
    /// Open (or create) the SQLCipher store described by `config`. See the
    /// module docs for the full open lifecycle.
    pub fn open(config: DatabaseConfig) -> Result<Self> {
        let path_str = config
            .path
            .to_str()
            .ok_or_else(|| DatabaseError::ValidationError {
                reason: "database path must be valid UTF-8".to_string(),
            })?;

        // Acquire the advisory file lock BEFORE opening SQLite so a
        // second process racing us gets a clean `VaultAlreadyOpenElsewhere`
        // instead of colliding on the WAL pragma or migration writes.
        let lock = DatabaseLock::try_acquire(&config.path).map_err(map_lock_error)?;

        let hlc = HlcService::new();
        let ctx = ConnectionContext::new();
        let mut conn = open_and_init_db(
            path_str,
            config.key.as_str(),
            config.create_if_missing,
            hlc.clone(),
            Arc::clone(&config.signature_provider),
            ctx.clone(),
        )?;

        conn.set_limit(
            rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
            guard::limit_value(config.max_value_bytes),
        )
        .map_err(DatabaseError::from)?;

        let migrations = run_migrations(&mut conn, config.migration_source.as_ref())?;
        let migrations_applied = migrations.crate_applied + migrations.consumer_applied > 0;

        // Run the consumer bootstrap hook inside a fresh transaction the
        // crate owns. The hook returns the device UUID for this open and
        // may write consumer-owned rows (per-installation device registry
        // lookup, Genesis vault-identity minting, ...); either the hook
        // and its writes commit together, or both are rolled back. The
        // returned UUID is also used for HLC init, scanner attribution,
        // and `Database::device_id()` — all three see the same value for
        // this handle.
        let device_uuid = {
            let tx = conn.transaction().map_err(DatabaseError::from)?;
            let uuid = config.bootstrap.bootstrap(&tx)?;
            tx.commit().map_err(DatabaseError::from)?;
            uuid
        };

        hlc.initialize_in_place(&conn, device_uuid)
            .map_err(DatabaseError::from)?;

        // A table a migration renamed still carries the triggers and the
        // signatures made for its old name, and a table a migration rebuilt
        // holds values that kept their HLCs but no valid signature. Before
        // the triggers are set up: the old ones would pass for those of a
        // new table of that name, and a rebuilt table is told by having none.
        sign_upgrade::sign_renamed_tables(&mut conn, &hlc, config.signature_provider.as_ref())?;

        let triggers_already_current =
            ensure_triggers_initialized(&mut conn, config.trigger_version)?;
        if migrations_applied && triggers_already_current {
            refresh_triggers_for_all_tables(&mut conn)?;
        }
        ensure_triggers_for_all_tables(&mut conn)?;

        // Before the stamp pass: rows it stamps are writes of this open,
        // which ship anyway and need no resend.
        sign_upgrade::sign_existing_values(&mut conn, &hlc, config.signature_provider.as_ref())?;
        stamp::stamp_unstamped_rows(&mut conn, &hlc, config.signature_provider.as_ref())?;

        // Migrations may have created what held changes wait for.
        let last_retry = {
            let mut policy = SignatureApplyPolicy::new(config.signature_provider.as_ref());
            let options = HoldOptions {
                limits: config.hold_limits,
                policy: config.hold_policy.as_ref(),
            };
            hold_retry::after_schema_change(&mut conn, &hlc, &mut policy, options)
        };

        Ok(Database {
            inner: Arc::new(DatabaseInner {
                conn: Mutex::new(conn),
                context: ctx,
                hlc,
                signature_provider: config.signature_provider,
                migration_source: config.migration_source,
                device_uuid,
                max_transaction_bytes: config.max_transaction_bytes,
                max_value_bytes: config.max_value_bytes,
                hold_limits: config.hold_limits,
                hold_policy: config.hold_policy,
                last_retry: Mutex::new(last_retry),
                lock,
            }),
        })
    }

    /// Tells `observer` which tables each committed transaction changed, whatever wrote them: a
    /// [`Self::write`], a remote batch applied by the apply pipeline, or raw SQL through
    /// `with_connection` (feature `raw-connection`). Replaces the previous observer.
    ///
    /// The observer runs on the writing thread inside SQLite's commit hook, with the connection
    /// still locked: it must return quickly, must not touch this `Database`, and should only
    /// queue the names for another thread. It sees every table, including `_no_sync` tables, but not
    /// the crate's own bookkeeping tables (`haex_crdt_*`, `haex_app_migrations_*`); a consumer
    /// that wants fewer filters them. Tables are
    /// reported per transaction, deduplicated. A commit that SQLite then fails to finish (a full
    /// disk) has still been reported, so treat a report as "may have changed". A panic in the
    /// observer is swallowed.
    pub fn observe_committed_changes(
        &self,
        observer: impl Fn(&std::collections::BTreeSet<String>) + Send + Sync + 'static,
    ) {
        self.inner.context.set_observer(Some(Arc::new(observer)));
    }

    /// The HLC service this store owns. Callers that want to observe the
    /// current transaction-HLC or seed an out-of-band timestamp can grab it
    /// here without touching the raw connection.
    pub fn hlc(&self) -> &HlcService {
        &self.inner.hlc
    }

    /// The device UUID returned by the consumer's `DatabaseBootstrap` hook
    /// for this open. Convenience for consumers that want to log or display
    /// it alongside sync progress.
    pub fn device_id(&self) -> Uuid {
        self.inner.device_uuid
    }

    /// Re-run the migration engine. `Database::open` already calls this once,
    /// so callers only need it after they mutate the connection out-of-band
    /// (e.g. a test that resets state) or when driving a redundant retry.
    /// Tables the migrations created get their CRDT triggers, and rows the
    /// migrations inserted get stamped as on open, before this returns.
    pub fn apply_migrations(&self) -> Result<MigrationReport> {
        self.with_locked_conn(|conn| {
            // Rows a migration writes are signed before that migration
            // commits (spec 003): in one provider call while signing is
            // deferred, which ends with the first commit, and in their
            // triggers after that.
            let mut report = {
                let _signing = self.inner.context.defer_signing();
                let provider = self.inner.signature_provider.as_ref();
                let previous_schema = RefCell::new(schema::synced_table_columns(conn)?);
                run_migrations_with(
                    conn,
                    self.inner.migration_source.as_ref(),
                    &|tx, renamed| {
                        let current_schema = schema::synced_table_columns(tx)?;
                        let previous = previous_schema.borrow().clone();
                        let mut renamed_tables = std::collections::HashSet::new();
                        for table in current_schema.keys() {
                            if crate::crdt::trigger::has_misplaced_triggers(tx, table)
                                .map_err(DatabaseError::from)?
                            {
                                renamed_tables.insert(table.as_str());
                            }
                        }
                        for (table, columns) in &current_schema {
                            match previous.get(table) {
                                Some(old_columns) => {
                                    let added: Vec<String> = columns
                                        .iter()
                                        .filter(|column| !old_columns.contains(column))
                                        .cloned()
                                        .collect();
                                    if !added.is_empty() {
                                        schema::baseline_added_columns(tx, table, &added)?;
                                    }
                                    if renamed_tables.contains(table.as_str()) {
                                        sign_upgrade::resign_table_identity(
                                            tx,
                                            table,
                                            &self.inner.hlc,
                                            provider,
                                        )?;
                                    }
                                }
                                None => {
                                    sign_upgrade::resign_table_identity(
                                        tx,
                                        table,
                                        &self.inner.hlc,
                                        provider,
                                    )?;
                                }
                            }
                        }
                        for rename in renamed {
                            let context = &self.inner.context;
                            context.rename_pending_column(&rename.table, &rename.old, &rename.new);
                        }
                        self.inner.context.remove_pending_for_missing_tables(tx)?;
                        sign_pending(tx, &self.inner.context, provider).map(|_| {
                            *previous_schema.borrow_mut() = current_schema;
                        })
                    },
                )?
            };
            if report.crate_applied + report.consumer_applied > 0 {
                refresh_triggers_for_all_tables(conn)?;
            } else {
                ensure_triggers_for_all_tables(conn)?;
            }
            stamp::stamp_unstamped_rows(
                conn,
                &self.inner.hlc,
                self.inner.signature_provider.as_ref(),
            )?;
            report.retry = self.retry_after_schema_change(conn);
            Ok(report)
        })
    }

    /// Install CRDT metadata + triggers on `table_name`, backfilling any
    /// pre-existing rows so they immediately participate in LWW (plan §6).
    ///
    /// Refuses a table whose name ends in `_no_sync`: such tables are never
    /// synchronized and never carry CRDT metadata.
    ///
    /// See [`InstallCrdtOptions`] for the reinstall knob.
    pub fn install_crdt(&self, table_name: &str, opts: InstallCrdtOptions) -> Result<()> {
        let provider = Arc::clone(&self.inner.signature_provider);
        self.with_locked_conn(|conn| {
            install::install_crdt(conn, table_name, opts, &self.inner.hlc, provider.as_ref())
        })
    }

    /// List every table the trigger installer has marked dirty since the
    /// last drain. Wraps [`scan_dirty_tables`] with the store's connection
    /// lock so callers don't have to hold it themselves.
    pub fn scan_dirty_tables(&self) -> Result<Vec<String>> {
        self.with_locked_conn(|conn| scan_dirty_tables(conn).map_err(Error::from))
    }

    /// Scan one table for local changes newer than `after_hlc`. See
    /// [`scan_table_for_local_changes`] and [`ScanFilters`] for the filter
    /// semantics; this method injects the store's device id automatically so
    /// scanner-side authoring attribution matches what the apply pipeline
    /// will see on the receiver. Pass [`ScanFilters::default()`] for an
    /// unfiltered scan.
    pub fn scan_table_for_local_changes(
        &self,
        table_name: &str,
        after_hlc: Option<&str>,
        filters: ScanFilters<'_>,
    ) -> Result<Vec<ColumnChange>> {
        let device_str = self.inner.device_uuid.to_string();
        self.with_locked_conn(|conn| {
            scan_table_for_local_changes(conn, table_name, after_hlc, &device_str, filters)
                .map_err(Error::from)
        })
    }

    /// Merge a remote batch into the local DB using a
    /// [`SignatureApplyPolicy`] built from this store's configured
    /// [`SignatureProvider`] — same trust contract as before this facade's
    /// widening (plan §4.2), same conceptual outcome. The return type
    /// widened from `ApplyReport` to [`ApplyOutcome`] (which wraps
    /// `ApplyReport` unchanged) because the indexed skip detail is more
    /// information for existing callers at no extra cost: every prior
    /// caller reading `.applied` / `.skipped_*` still finds them, now one
    /// field deeper at `.report.*`.
    ///
    /// A transaction group that cannot apply yet (an incomplete row, a
    /// missing table or column, a failing constraint, a hold of the
    /// configured [`HoldPolicy`]) is held whole and retried later, and the
    /// call retries the held groups its batch can complete; a group beyond
    /// its scope's hold limit is refused. `ApplyOutcome::groups` lists them.
    /// Progress per origin rises in the same transaction (see
    /// [`Self::progress`]).
    pub fn apply_remote_changes(&self, changes: RemoteChanges) -> Result<ApplyOutcome> {
        let provider = Arc::clone(&self.inner.signature_provider);
        self.with_locked_conn(|conn| {
            let mut policy = SignatureApplyPolicy::new(provider.as_ref());
            apply_remote_changes_with(
                conn,
                changes,
                &self.inner.hlc,
                &mut policy,
                self.hold_options(),
            )
        })
    }

    /// Purge delete-log rows per [`RetentionPolicy`]. `before_prune` runs
    /// inside the tx before the actual DELETE, so a consumer can advance
    /// per-space sync anchors atomically alongside the retention pass.
    pub fn cleanup_deleted_rows<F>(
        &self,
        policy: RetentionPolicy,
        before_prune: F,
    ) -> Result<CleanupResult>
    where
        F: FnOnce(&rusqlite::Transaction, Option<&str>) -> std::result::Result<(), DatabaseError>,
    {
        self.with_locked_conn(|conn| {
            cleanup_deleted_rows(conn, policy, before_prune).map_err(Error::from)
        })
    }

    /// Escape hatch — the raw `rusqlite::Connection` under the store's lock.
    /// Behind the `raw-connection` feature per plan §6: both consumers must
    /// link the same `rusqlite` crate instance for the callback types to
    /// match.
    #[cfg(feature = "raw-connection")]
    pub fn with_connection<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R>,
    {
        let guard = self
            .inner
            .conn
            .lock()
            .map_err(|_| DatabaseError::MutexPoisoned {
                reason: "Database connection mutex poisoned".to_string(),
            })?;
        f(&guard)
    }

    // ---- internal helpers ------------------------------------------------

    fn with_locked_conn<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R>,
    {
        let mut guard = self
            .inner
            .conn
            .lock()
            .map_err(|_| DatabaseError::MutexPoisoned {
                reason: "Database connection mutex poisoned".to_string(),
            })?;
        match catch_unwind(AssertUnwindSafe(|| f(&mut guard))) {
            Ok(result) => result,
            Err(payload) => {
                drop(guard);
                resume_unwind(payload);
            }
        }
    }
}

/// Map a [`DatabaseLockError`] into the crate's top-level [`Error`], routing
/// genuine contention into the distinct
/// [`DatabaseError::VaultAlreadyOpenElsewhere`] variant so UI callers can
/// render a "database already open elsewhere" message rather than a raw
/// filesystem error.
fn map_lock_error(err: DatabaseLockError) -> Error {
    match err {
        DatabaseLockError::AlreadyHeld { path, source } => {
            DatabaseError::VaultAlreadyOpenElsewhere { path, source }.into()
        }
        DatabaseLockError::Io { path, source } => DatabaseError::IoError { path, source }.into(),
    }
}

#[cfg(test)]
mod tests;
