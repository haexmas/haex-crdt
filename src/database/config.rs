//! Database configuration types (see plan §6).
//!
//! [`DatabaseConfig`] is the single input to [`super::Database::open`]. It ties
//! together the four consumer-owned traits — `DatabaseBootstrap`,
//! `SignatureProvider`, `MigrationSource`, and (implicitly, via
//! `SqlCipherKey`) the encryption key — and the crate-owned parameters that
//! affect open semantics (path, create-flag, trigger-schema version).

use std::path::PathBuf;
use std::sync::Arc;

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crdt::hold::{HoldLimits, HoldPolicy};
use crate::device_id::DatabaseBootstrap;
use crate::migration::MigrationSource;
use crate::signature::SignatureProvider;

/// The default trigger-schema version [`super::Database::open`] passes to
/// `ensure_triggers_initialized` when the config leaves it unset. Bump the
/// crate-side default in lockstep with any trigger-shape change so open
/// upgrades the DB in place.
pub const DEFAULT_TRIGGER_VERSION: i32 = 6;

/// Default of [`DatabaseConfig::max_value_bytes`]: SQLite's own default for
/// `SQLITE_LIMIT_LENGTH`, so a consumer that does not lower it sees no change.
pub const MAX_VALUE_BYTES: usize = 1_000_000_000;

/// SQLCipher encryption key, passed verbatim to `PRAGMA key = ?`. The wrapper
/// is a passthrough newtype — the consumer decides whether to hand a
/// passphrase (`"correct horse battery staple"`) or a raw-hex spelling
/// (`"x'ABCD...F0'"`) that SQLCipher recognises directly.
///
/// The wrapper exists so the surrounding type shape (`DatabaseConfig`) makes it
/// syntactically obvious what the value is, and so a future protocol shift
/// (`kdf_iter=N`, PBKDF2 salt injection) can land without breaking the outer
/// public signature. The buffer is held in a `Zeroizing<String>` so it is
/// erased on drop; `Clone` still works because cloning a `Zeroizing` value
/// produces another erasing copy, never a plain `String`.
#[derive(Clone)]
pub struct SqlCipherKey(Zeroizing<String>);

impl SqlCipherKey {
    /// Wrap a caller-owned key string. The value is never logged, and cloning
    /// it (see `Clone` above) never produces a copy that outlives this type's
    /// own erasure on drop.
    pub fn new(key: impl Into<String>) -> Self {
        SqlCipherKey(Zeroizing::new(key.into()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl Zeroize for SqlCipherKey {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

// The inner `Zeroizing<String>` erases the buffer when this value drops.
impl ZeroizeOnDrop for SqlCipherKey {}

/// Configuration passed to [`super::Database::open`].
///
/// `Clone` because open takes it by value but downstream owners (tests, a
/// wrapper store, a re-open loop) frequently want to build one config and
/// hand copies around.
#[derive(Clone)]
pub struct DatabaseConfig {
    /// Absolute filesystem path to the SQLCipher database. `":memory:"` is
    /// not supported: `open` requires WAL journaling, which an in-memory
    /// database cannot provide.
    pub path: PathBuf,
    /// Encryption key — see [`SqlCipherKey`].
    pub key: SqlCipherKey,
    /// If true, `open` creates the file if it does not exist yet. If false,
    /// missing files fail with `DatabaseError::ConnectionFailed` — matches
    /// the SQLCipher/rusqlite semantics of `OpenFlags::SQLITE_OPEN_CREATE`.
    pub create_if_missing: bool,
    /// Consumer bootstrap hook. Runs after migrations, before HLC init, in a
    /// transaction the crate commits on `Ok` or rolls back on `Err`. Returns
    /// the UUID that scopes this logical replica's HLC state for this open,
    /// and may write consumer-owned rows in the same atomic step. See
    /// [`DatabaseBootstrap`] for the full contract.
    pub bootstrap: Arc<dyn DatabaseBootstrap>,
    /// Provider called during the apply-pipeline preflight and (later) any
    /// local sign-on-write path a consumer builds on top. See
    /// [`SignatureProvider`] for the trust contract.
    pub signature_provider: Arc<dyn SignatureProvider>,
    /// Source of consumer-owned schema migrations. The crate-owned
    /// bookkeeping migrations are compiled in and applied automatically.
    pub migration_source: Arc<dyn MigrationSource>,
    /// The CRDT trigger-schema version the store should install on open.
    /// Bumping this on the next release triggers a rewrite via
    /// `ensure_triggers_initialized`. Defaults to
    /// [`DEFAULT_TRIGGER_VERSION`].
    pub trigger_version: i32,
    /// Upper bound for the serialized parameters of all writes in one
    /// [`super::Database::write`] transaction. Large payloads belong in file
    /// storage, not in CRDT columns. Defaults to
    /// [`crate::MAX_CRDT_TRANSACTION_BYTES`].
    pub max_transaction_bytes: usize,
    /// Upper bound for one string or BLOB value, and for one row, on the
    /// connection (`SQLITE_LIMIT_LENGTH`). A statement that would build or
    /// read a larger value fails with
    /// [`crate::db::error::DatabaseError::ValueTooLarge`] before the value is
    /// allocated. Unlike [`Self::max_transaction_bytes`] it also bounds values
    /// SQL computes itself (`zeroblob`, `randomblob`, `printf`, `replace`,
    /// `group_concat`). A [`crate::SqlGuard`] can lower it for one statement.
    /// It also bounds the rows of `sqlite_master`, so it must leave room for
    /// the SQL of every table and trigger.
    /// Defaults to [`MAX_VALUE_BYTES`]; SQLite caps it at its compile-time
    /// maximum.
    pub max_value_bytes: usize,
    /// How much the store may hold of remote changes that cannot apply yet;
    /// a group beyond it is refused and sent again later. Defaults to
    /// [`HoldLimits::default`], 256 MiB per scope and for unscoped groups.
    pub hold_limits: HoldLimits,
    /// The consumer's scopes and reasons of its own to hold a remote group.
    /// Asked on every apply, retry and the automatic retry after a
    /// migration. Defaults to [`crate::NoHoldPolicy`].
    pub hold_policy: Arc<dyn HoldPolicy>,
}

/// Options controlling [`super::Database::install_crdt`]. Defaults to a fresh
/// install that refuses to overwrite an already-CRDT-managed table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstallCrdtOptions {
    /// When `true`, `install_crdt` on an already-CRDT-managed table only
    /// reinstalls the triggers — the metadata columns and any row-level
    /// state are left untouched, and the backfill pass is skipped. When
    /// `false` (default), such a call errors with
    /// [`crate::error::Error::CrdtAlreadyInstalled`].
    pub allow_reinstall: bool,
}

#[cfg(test)]
mod tests;
