//! Reserved names for CRDT bookkeeping tables and SQLite user-defined
//! functions. `haex-vault` currently generates these from a build script;
//! this crate hard-codes them, so no build step is required.
//!
//! Every table declared here carries the `_no_sync` suffix. Per the v0.1.1
//! integration decision D-1, that suffix is the sole rule the CRDT layer
//! uses to exclude a table from sync — the crate's own bookkeeping follows
//! the same convention user tables must follow.

/// Storage for CRDT-scoped configuration rows (HLC timestamps, etc.).
pub const TABLE_CRDT_CONFIGS: &str = "haex_crdt_configs_no_sync";

/// Set of tables that have unpushed local CRDT changes.
pub const TABLE_CRDT_DIRTY_TABLES: &str = "haex_crdt_dirty_tables_no_sync";

/// Journal of applied crate-owned CRDT bookkeeping migrations (see plan §4.3).
/// Compiled-in list lives in `db::migrations::bootstrap::CRATE_MIGRATIONS`;
/// reconciled on every open against that list and never against the consumer's
/// `MigrationSource`.
pub const TABLE_CRDT_MIGRATIONS: &str = "haex_crdt_migrations_no_sync";

/// Journal of applied consumer-owned schema migrations (see plan §4.3).
/// Reconciled on every open against the consumer's [`crate::MigrationSource`]
/// and never against the crate's compiled-in list.
pub const TABLE_APP_MIGRATIONS: &str = "haex_app_migrations_no_sync";

/// Remote transaction groups the store holds because they cannot apply yet,
/// one row per group (spec 002).
pub const TABLE_HELD_GROUPS: &str = "haex_crdt_held_groups_no_sync";

/// The rows each held group writes, for finding a group by row (spec 002).
pub const TABLE_HELD_ROWS: &str = "haex_crdt_held_rows_no_sync";

/// Per-origin sync progress: the newest HLC received from each origin, and
/// the floor a refused group sets (spec 002).
pub const TABLE_ORIGIN_PROGRESS: &str = "haex_crdt_origin_progress_no_sync";

/// Columns this store sends again under a new delivery HLC, with their
/// signed value and HLC unchanged: a row a delete left standing, and every
/// value after the signature upgrade (spec 003).
pub const TABLE_RESEND: &str = "haex_crdt_resend_no_sync";

/// The columns this store dropped from its synced tables and has not added
/// again (spec 014).
pub const TABLE_DROPPED_COLUMNS: &str = "haex_crdt_dropped_columns_no_sync";
