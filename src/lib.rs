//! `haex-crdt` — SQLite + SQLCipher storage with column-level LWW CRDT sync.
//!
//! [`Database`] opens an encrypted database file and runs the consumer's
//! migrations. [`Database::write`] stamps and signs the synced values it
//! writes, [`Database::scan_table_for_local_changes`] lists them for a peer,
//! and [`Database::apply_remote_changes`] merges what a peer sends, holding
//! what cannot apply yet. What exceeds a hold limit is refused instead, and
//! the next pull asks for it again. Sync transport and identity stay with the consumer,
//! which plugs in through [`DatabaseBootstrap`], [`MigrationSource`] and
//! [`SignatureProvider`].
//!
//! # Guarded SQL
//!
//! [`Database::write_guarded`] and [`Database::read_guarded`] run SQL from a
//! less trusted caller (for example an extension) on the same paths as
//! [`Database::write`] and [`Database::read`], with a consumer [`SqlGuard`]:
//! a SQLite authorizer and an optional progress callback that are installed
//! only while the caller's statement is prepared and stepped, never around the
//! crate's own statements. Denials, interrupts and a second statement in the
//! SQL are typed errors ([`db::error::DatabaseError::SqlGuardDenied`],
//! [`db::error::DatabaseError::SqlGuardInterrupted`],
//! [`db::error::DatabaseError::MultipleStatements`]); an interrupt rolls the
//! whole transaction back. [`CrdtTransaction::query_with_columns`] reports the
//! column names also for an empty result.
//!
//! [`Database::write_guarded_with`] takes [`GuardedWriteOptions`]: schema mode
//! for migrations (foreign keys off, `foreign_key_check` before the commit,
//! [`CrdtTransaction::copy_rows_verbatim`] for a table rebuild that keeps
//! every row's CRDT metadata) and local mode for device-local tables without
//! CRDT columns. In every guarded write a `CREATE TABLE` or `ALTER TABLE`
//! recreates the table's triggers in the same transaction. See
//! [`database::guard`] and [`database::schema`].
//!
//! # Public dependency version contract
//!
//! [`Database::write`], [`Database::read`] and the trait seams expose types
//! from `rusqlite`, `sqlparser` and `uhlc`. These crates are re-exported below so
//! consumers can use the exact versions resolved by `haex-crdt`.

pub mod crdt;
pub mod database;
pub mod db;
mod derived_id;
pub mod device_id;
pub mod error;
pub mod migration;
pub mod signature;
pub mod table_names;

/// Re-export for the `rusqlite` types in [`Database::write`] / [`Database::read`].
pub use rusqlite;
/// Re-export for the statements the SQL parsing helpers return.
pub use sqlparser;
/// Re-export for the HLC timestamps in the public API.
pub use uhlc;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use crdt::sign::disable_signing_for_cost_measurement;
pub use derived_id::{derived_id, register_derived_id_udf};
pub use device_id::{DatabaseBootstrap, StaticDeviceId};
pub use error::{Error, MigrationJournal, Result};
pub use migration::{MigrationName, MigrationSource, StaticMigrationSource};
pub use signature::{
    AuthorId, RemoteChanges, SignatureProvider, Verdict, PARALLEL_SIGNING_THRESHOLD,
};
#[cfg(any(test, feature = "test-support"))]
pub use signature::{NoopSignatureProvider, TestSigner};

pub use crdt::apply::{
    apply_remote_changes, apply_remote_changes_with, column_sig_preimage,
    column_sig_preimage_from_parts, delete_shadows_insert, should_propagate_delete, ApplyOutcome,
    ApplyPolicy, ApplyReport, ColumnDecision, Conflict, ConflictKey, ConstraintDecision,
    DisplacedValue, IndexedChange, LocalWriteKind, OpenedConflict, RowDecision, RowInput, RowWrite,
    SignatureApplyPolicy, SignatureWrite, SkipReason, SkippedChange, WrittenColumn,
};
pub use crdt::cleanup::{
    cleanup_deleted_rows, compute_cutoff, get_crdt_stats, with_fk_disabled, CleanupResult,
    CrdtStats, ForeignKeyGuard, RetentionPolicy,
};
pub use crdt::hlc::{
    compare_hlc_strings, hlc_is_from_node, hlc_is_newer, hlc_just_below, hlc_max, hlc_min,
    hlc_origin, remote_hlc_drift, HlcError, HlcService, MAX_REMOTE_HLC_DRIFT,
};
pub use crdt::hold::{
    GroupOutcome, GroupRef, GroupView, HeldGroup, HeldReason, Hold, HoldLimits, HoldOptions,
    HoldPolicy, ImportedGroup, NoHoldPolicy, RefusalReason, Refused, DEFAULT_HOLD_LIMIT_BYTES,
};
pub use crdt::progress::ProgressVector;
pub use crdt::scanner::{
    paginate_changes, scan_dirty_tables, scan_table_for_local_changes, ColumnChange, Paginable,
    ScanFilters, PULL_PAGE_BUDGET,
};
pub use crdt::sign::udf::register_sign_column_udf;
pub use crdt::trigger::{
    drop_triggers_for_table, ensure_crdt_columns, ensure_crdt_columns_and_triggers,
    get_table_schema, is_safe_identifier, setup_triggers_for_table, ColumnInfo, CrdtSetupError,
    TriggerSetupResult, UniqueIndexReason,
};

pub use db::connection_context::ConnectionContext;
pub use db::core::{
    convert_value_ref_to_json, extract_primary_table_name_from_sql, extract_table_names_from_sql,
    extract_table_names_from_statement, install_tx_hlc_hooks, open_and_init_db,
    parse_single_statement, parse_sql_statements, register_current_hlc_udf,
    statement_has_returning, strip_main_schema_prefix, ValueConverter, BLOB_HEX_TAG,
    DRIZZLE_STATEMENT_BREAKPOINT, MAX_CRDT_TRANSACTION_BYTES,
};
pub use db::init::{
    discover_crdt_tables, ensure_triggers_for_all_tables, ensure_triggers_initialized,
    CONFIG_KEY_TRIGGERS_ENABLED, CONFIG_KEY_TRIGGER_VERSION,
};
pub use db::lock::{DatabaseLock, DatabaseLockError};
pub use db::migrations::{run_migrations, MigrationReport, CRATE_MIGRATIONS};
pub use table_names::{
    TABLE_APP_MIGRATIONS, TABLE_CRDT_CONFIGS, TABLE_CRDT_DIRTY_TABLES, TABLE_CRDT_MIGRATIONS,
    TABLE_DROPPED_COLUMNS, TABLE_HELD_GROUPS, TABLE_HELD_ROWS, TABLE_ORIGIN_PROGRESS, TABLE_RESEND,
};

pub use database::{
    serialized_parameter_bytes, CrdtTransaction, Database, DatabaseConfig, GuardedWriteOptions,
    InstallCrdtOptions, QueryRows, ReadOnlyConnection, RetryResult, SqlAuthorizer, SqlCipherKey,
    SqlGuard, SqlProgress, DEFAULT_TRIGGER_VERSION, MAX_VALUE_BYTES,
};
/// Re-export of the authorizer types a [`SqlGuard`] works with.
pub use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
