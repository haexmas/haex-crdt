//! Crate-owned CRDT bookkeeping migrations, compiled into `haex-crdt`.
//!
//! These are journaled in [`crate::table_names::TABLE_CRDT_MIGRATIONS`] and
//! versioned with the crate; consumers do **not** supply them (see plan §4.3).
//! The engine reconciles this list against the crate's own journal only —
//! never against a consumer's [`crate::MigrationSource`] — so a valid
//! crate-owned migration is never wrongly reported as missing from a
//! consumer source.
//!
//! Applied content is frozen. Once a version of this crate has shipped a
//! migration, its SQL text is immutable — the engine's SHA-256 drift check
//! aborts open on any post-hoc edit. New CRDT-bookkeeping work goes into a
//! new migration name, never into an existing one.
//!
//! The bootstrap was already shipped and journaled under this name in
//! **v0.1.0**. Its identifier renames are an explicit compatibility exception:
//! `compat` renames the existing schema and converts only the exact released
//! v0.1.0 digest to the current one. Other differing digests still abort open.
//! Further schema changes must use new migrations.
//!
//! Verify released content with `git tag` and
//! `git show <tag>:src/db/migrations/sql/<name>.sql`. An unreleased crate
//! version does not make an already released migration editable. Databases
//! from unreleased intermediate versions are expected to be deleted and
//! recreated; their bootstrap digests have no compatibility conversion.

/// The compiled-in list of crate-owned migrations, in apply order.
///
/// Entries are `(migration_name, sql_content)`. `migration_name` is the
/// canonical identifier stored in the journal — keep it stable across
/// releases. `sql_content` may contain multiple statements separated by the
/// Drizzle-style `--> statement-breakpoint` marker (see
/// [`crate::DRIZZLE_STATEMENT_BREAKPOINT`]).
pub const CRATE_MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_crdt_bootstrap",
        include_str!("sql/0001_crdt_bootstrap.sql"),
    ),
    // The insert trigger looks up a row's tombstone on every insert.
    (
        "0002_deleted_rows_row_index",
        include_str!("sql/0002_deleted_rows_row_index.sql"),
    ),
    // Remote transaction groups that cannot apply yet (spec 002).
    ("0003_held_groups", include_str!("sql/0003_held_groups.sql")),
    // Per-origin sync progress (spec 002).
    (
        "0004_origin_progress",
        include_str!("sql/0004_origin_progress.sql"),
    ),
    // Columns to send again under a new delivery HLC (spec 003).
    ("0005_resend", include_str!("sql/0005_resend.sql")),
    (
        "0006_resend_kept_against",
        include_str!("sql/0006_resend_kept_against.sql"),
    ),
    // Displaced UNIQUE values, synced to every store (spec 011).
    ("0007_conflicts", include_str!("sql/0007_conflicts.sql")),
    // The survivor a merge's delete names, synced with it (spec 011).
    ("0008_merged_into", include_str!("sql/0008_merged_into.sql")),
    // A refused group's request, kept until a pull completes (spec 013).
    (
        "0009_origin_progress_pending",
        include_str!("sql/0009_origin_progress_pending.sql"),
    ),
    // Columns this store dropped, whose late values it discards (spec 014).
    (
        "0010_dropped_columns",
        include_str!("sql/0010_dropped_columns.sql"),
    ),
];
