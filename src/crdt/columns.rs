//! Well-known implicit column and function names used by the CRDT
//! transformer, trigger installer, and scanner. Extracted so files that
//! only need the names (e.g. the SQL transformer) don't have to pull in
//! the full trigger module.
//!
//! # The name-suffix rule
//!
//! One suffix governs CRDT participation: **`_no_sync`**, on tables *and*
//! columns. It means the thing is not part of CRDT sync at all — never
//! shipped, and not tracked either. Not shipped because the state must
//! stay on this device (per-device sync cursors above all, since shipping
//! one to another device of the same user would clobber that device's
//! cursor). Not tracked because a column that cannot travel must not
//! advance the row's bookkeeping — tracking it would let a write that can
//! never travel queue a sync round for nothing.
//!
//! Because the rule is one rule, neither the trigger installer nor
//! [`crate::crdt::scanner::scan_table_for_local_changes`] needs an
//! exception list: both reduce to "not a PK and not `_no_sync`-suffixed",
//! and the crate's own three metadata columns
//! ([`HLC_TIMESTAMP_COLUMN`], [`COLUMN_HLCS_COLUMN`],
//! [`COLUMN_SIGS_COLUMN`]) are caught by the same predicate because their
//! names carry the suffix too. There is no way for the two sides to
//! disagree about which columns participate.
//!
//! The rule is absolute at both scopes. `CrdtTransformer` leaves a
//! `_no_sync` table's DDL and writes alone, and `install_crdt` refuses such
//! a table with a validation error, so no table carrying the suffix is
//! ever given CRDT metadata.

/// Hybrid Logical Clock timestamp for the row (row-scoped). The `_no_sync`
/// suffix keeps this structural CRDT metadata out of both the trigger
/// installer's tracked-columns list and the scanner's emitted columns —
/// shipping the CRDT's own bookkeeping as a data change would be
/// meaningless (see the module docs above).
pub const HLC_TIMESTAMP_COLUMN: &str = "haex_hlc_no_sync";

/// Per-column HLC timestamp map, JSON-encoded. The `_no_sync` suffix keeps
/// this structural CRDT metadata out of the tracked-columns list and off
/// the wire (see the module docs above).
pub const COLUMN_HLCS_COLUMN: &str = "haex_column_hlcs_no_sync";

/// Per-column signature map, JSON-encoded: this store's own signature of a
/// column as lowercase hex, or a peer's signature as it arrived. Every
/// column a scan ships has an entry (spec 003). The `_no_sync` suffix keeps this
/// structural CRDT metadata out of the tracked-columns list and off the
/// wire (see the module docs above).
pub const COLUMN_SIGS_COLUMN: &str = "haex_column_sigs_no_sync";

/// Delete-event log: one row per hard-delete on a CRDT-managed table.
/// Business tables carry no soft-delete column; the BEFORE-DELETE trigger
/// writes a row here with `table_name`, `row_pks`, and the transaction HLC
/// so the scanner can propagate the delete on the next sync.
pub const DELETED_ROWS_TABLE: &str = "haex_deleted_rows";

/// Conflict table (spec 011): one row per collision on a `UNIQUE` index that
/// is not a merge index, holding the values the clear displaced. A synced
/// crate table, so every store holds the same conflicts.
pub const CONFLICTS_TABLE: &str = "haex_conflicts";

/// Merge records (spec 011): one row per row a merge index merged into a
/// survivor, naming both by their canonical row keys. A synced crate table,
/// so every store moves the merged row and redirects its late changes.
pub const MERGED_ROWS_TABLE: &str = "haex_merged_rows";

/// UDF that returns a fresh UUIDv4, exposed on every SQLCipher connection.
pub const UUID_FUNCTION_NAME: &str = "gen_uuid";

/// UDF that returns the id derived from a natural key (spec 005), exposed
/// on every SQLCipher connection. See [`crate::derived_id`].
pub const DERIVED_ID_FUNCTION_NAME: &str = "crdt_derived_id";

/// UDF that returns the current HLC timestamp, exposed on every SQLCipher
/// connection. Bound to `HlcService` per connection.
pub const HLC_FUNCTION_NAME: &str = "current_hlc";

/// UDF the CRDT triggers call for every column they stamp: signs it, or in
/// a transaction the crate opened records it for signing before `COMMIT`
/// (spec 003). See [`crate::register_sign_column_udf`].
pub const SIGN_FUNCTION_NAME: &str = "haex_sign_column";
