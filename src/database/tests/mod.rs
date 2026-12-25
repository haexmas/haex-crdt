//! `Database` test suite. Split into submodules to stay under the crate's
//! 500-LoC per-file budget:
//!
//! - [`open_errors`] — open failures: wrong key, missing file, missing directory
//! - [`open`] — open lifecycle, reopen, concurrent-open (lock), non-UTF-8,
//!   migration idempotence
//! - [`install_crdt`] — `install_crdt` semantics: empty, backfill, sig
//!   binding, reinstall refuse/allow, unsafe identifier
//! - [`migration_triggers`] — tables a later migration creates get CRDT triggers
//! - [`derived_id_rows`] — a migration re-keys rows to derived ids (signed again),
//!   stores creating the same natural key converge (spec 005)
//! - [`clock`] — a remote timestamp survives a restart
//! - [`composite_keys`] — a table keyed by the two references it joins
//!   merges one key's writes into one row (spec 011)
//! - [`noop_upsert`] — an upsert keeping a value still ships its new column HLC
//! - [`no_sync_edit`] — a `_no_sync`-only edit cannot shield a row from a remote delete
//! - [`delete_conflict`] — a delete against a concurrent update of its row
//! - [`partial_row`] — a local write on a row that has not fully arrived
//! - [`unique_conflict`] — two stores claiming one UNIQUE value for different rows,
//!   and the conflict that keeps the displaced value (spec 011)
//! - [`conflict_api`] — the conflicts an apply opens, read and resolved by
//!   table (spec 011)
//! - [`conflict_lifecycle`] — a resolved conflict stays resolved on every
//!   store; a new collision opens a new one (spec 011)
//! - [`unique_index_shapes`] — the same on several, composite, partial and
//!   expression UNIQUE indexes
//! - [`dropped_columns`] — a dropped column's records go with it
//! - [`dropped_columns_held`] — held values of a dropped, replaced or rebuilt
//!   column
//! - [`dropped_columns_sync`] — late values for a dropped column hold nothing,
//!   and it can be added again on every route (spec 014)
//! - [`migration_update`] — an `UPDATE` in a migration loses to every later
//!   edit and reaches peers past the old value (spec 014)
//! - [`delete_table_rename`] — deletes recorded before a table rename name
//!   the new table (spec 014)
//! - [`resend_forward`] — a landed resend is passed on until all stores hold
//!   the same (spec 014)
//! - [`held_unknown_signer`] — cells of an unknown signer do not join a held
//!   group and are requested again (spec 014)
//! - [`negative_zero`] — zero has one form in values, keys and signatures
//!   (spec 014)
//! - [`renamed_columns_resend`] — queued resends follow a column rename
//! - [`signed_value_types`] — a change of storage type only is signed
//! - [`delegates`] — method delegates (apply/scan/cleanup)
//! - [`stamp`] — open stamps rows the bootstrap hook wrote before the HLC
//!   existed
//! - [`signed_writes`] — every path that writes signs what it stamps
//! - [`sign_upgrade`], [`sign_upgrade_resume`], [`sign_upgrade_batches`],
//!   [`sign_upgrade_errors`] — a
//!   store written before signatures is signed once on its first open
//! - [`signed_write_errors`] — a write the provider cannot sign fails
//! - [`failed_statement_signing`] — a failed statement inside a write leaves
//!   the pending signatures as it found them (spec 006)
//! - [`signed_apply`], [`signed_retry`], [`signed_batch`] — a change that
//!   does not verify refuses or holds only its own group
//! - [`resend_delivery`], [`resend_prune`] — queued columns ship, page,
//!   apply and progress as a delivery of the resending store, and go with
//!   retention and their row
//! - [`resend_conflict`], [`resend_order`], [`resend_concurrent`],
//!   [`resend_replay`] — a row kept against an older delete reaches the
//!   deleting store whole, in any order, once ([`resend_support`] has the
//!   relay)
//! - [`write`] — `write` / `read`: one HLC per transaction, rollback, size
//!   limit, BLOB parameters, read-only guard
//! - [`read_pragma`] — `read` / `read_guarded` allow the `data_version`
//!   pragma FTS5 asks on every read and deny every other pragma
//! - [`parallel_signing`] — a commit signed on several threads stores what
//!   one thread would (spec 009)
//! - [`statement_reuse`] — a statement text that comes again in a transaction
//!   is prepared once and gives what it gave before (spec 009)
//! - [`guarded`] — `write_guarded` / `read_guarded`: authorizer window,
//!   typed denial, statement tail, progress interrupt, column names
//! - [`guarded_schema`] — schema changes in a guarded write: triggers,
//!   schema mode, verbatim rebuild, local mode
//!
//! Tests use a temp-file SQLCipher DB rather than `:memory:` —
//! `Database::open` insists on WAL journaling which `:memory:` cannot provide.

use std::collections::BTreeMap;
use std::sync::Arc;

use tempfile::TempDir;
use uuid::Uuid;

use super::*;
use crate::device_id::StaticDeviceId;
use crate::error::Result;
use crate::migration::{MigrationName, StaticMigrationSource};
use crate::signature::{AuthorId, SignatureProvider, TestSigner, Verdict};

mod added_column_baseline;
mod clock;
mod composite_keys;
mod conflict_api;
mod conflict_lifecycle;
mod crate_objects;
mod delegates;
mod delete_conflict;
mod delete_table_rename;
mod derived_id_rows;
mod dropped_columns;
mod dropped_columns_held;
mod dropped_columns_sync;
mod failed_statement_signing;
mod foreign_key_baseline;
mod guarded;
mod guarded_bookkeeping;
mod guarded_schema;
mod guarded_signing;
mod held_constraint;
mod held_import;
mod held_incomplete;
mod held_lifecycle;
mod held_limits;
mod held_policy;
mod held_real_values;
mod held_refetch;
mod held_schema;
mod held_support;
mod held_unique_delete;
mod held_unknown_signer;
mod insert_replace;
mod install_crdt;
mod key_rules_on_open;
mod merge_collisions;
mod merge_late;
mod merge_references;
mod merge_rewrite_unique;
mod merge_rows;
mod migration_column_rename;
mod migration_rename;
mod migration_triggers;
mod migration_update;
mod negative_zero;
mod no_sync_edit;
mod nocase_edit;
mod noop_upsert;
mod open;
mod open_errors;
mod open_old_store;
mod parallel_signing;
mod partial_row;
mod pk_only;
mod pk_update;
mod progress;
mod read_pragma;
mod reinsert;
mod renamed_columns;
mod renamed_columns_resend;
mod renamed_columns_two_stores;
mod resend_concurrent;
mod resend_conflict;
mod resend_delivery;
mod resend_forward;
mod resend_order;
mod resend_prune;
mod resend_replay;
mod resend_second_delete;
mod resend_support;
mod resign_rejected;
mod row_clock_only;
mod served_progress;
mod sign_upgrade;
mod sign_upgrade_batches;
mod sign_upgrade_errors;
mod sign_upgrade_resume;
mod signed_apply;
mod signed_batch;
mod signed_retry;
mod signed_value_types;
mod signed_write_errors;
mod signed_writes;
mod stamp;
mod statement_reuse;
mod sync_integrity;
mod tx_control;
mod unique_conflict;
mod unique_index_shapes;
mod write;
mod write_schema;

pub(super) fn source(entries: &[(&str, &str)]) -> Arc<StaticMigrationSource> {
    let mut m = BTreeMap::new();
    for (n, c) in entries {
        m.insert(MigrationName::from(*n), (*c).to_string());
    }
    Arc::new(StaticMigrationSource(m))
}

pub(super) struct Fixture {
    pub _tmp: TempDir,
    pub config: DatabaseConfig,
    pub device: Uuid,
}

impl Fixture {
    pub fn with_source(migration_source: Arc<dyn crate::migration::MigrationSource>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("database.db");
        let device = Uuid::new_v4();
        let config = DatabaseConfig {
            path,
            key: SqlCipherKey::new("test-key"),
            create_if_missing: true,
            bootstrap: Arc::new(StaticDeviceId(device)),
            signature_provider: Arc::new(TestSigner::new("vault")),
            migration_source,
            trigger_version: DEFAULT_TRIGGER_VERSION,
            max_transaction_bytes: crate::MAX_CRDT_TRANSACTION_BYTES,
            max_value_bytes: crate::MAX_VALUE_BYTES,
            hold_limits: crate::HoldLimits::default(),
            hold_policy: std::sync::Arc::new(crate::NoHoldPolicy),
        };
        Fixture {
            _tmp: tmp,
            config,
            device,
        }
    }

    pub fn new() -> Self {
        Self::with_source(source(&[]))
    }
}

/// `SignatureProvider` used by the backfill-sig-binding test — round-trips
/// the preimage into the sig so the persisted value can be reproduced by
/// re-running the same preimage function.
pub(super) struct EchoSignatureProvider;

impl SignatureProvider for EchoSignatureProvider {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        Ok(preimage.to_vec())
    }

    fn verify_column(&self, _preimage: &[u8], _sig: &serde_json::Value) -> Verdict {
        Verdict::Valid
    }

    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

/// `change` signed by a member of the fixtures' vault, as a peer signs what
/// it ships.
pub(super) fn signed(mut change: crate::ColumnChange) -> crate::ColumnChange {
    let preimage = crate::crdt::apply::column_sig_preimage(&change);
    let sig = TestSigner::new("vault").sign_column(&preimage).unwrap();
    change.sig = Some(serde_json::json!(hex(&sig)));
    change
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Assert that `err` is the typed `VaultAlreadyOpenElsewhere` variant.
pub(super) fn assert_already_open(err: &crate::Error) {
    assert!(
        matches!(
            err,
            crate::Error::Database(
                crate::db::error::DatabaseError::VaultAlreadyOpenElsewhere { .. }
            )
        ),
        "expected VaultAlreadyOpenElsewhere, got {err:?}",
    );
}
