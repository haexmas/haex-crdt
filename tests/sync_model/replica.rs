//! One replica of the model: a SQLCipher store on its own file, reopened in
//! place on a restart, with the operations a sync transport needs.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use haex_crdt::rusqlite::types::Value;
use haex_crdt::rusqlite::ToSql;
use haex_crdt::{
    column_sig_preimage, ColumnChange, Database, DatabaseConfig, MigrationName, ScanFilters,
    SignatureProvider, SkipReason, SqlCipherKey, StaticDeviceId, StaticMigrationSource, TestSigner,
    Verdict, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

use crate::scenario::{Op, State, MIGRATIONS, SELECT_NOTES, SELECT_TAGS};

pub struct Replica {
    _dir: TempDir,
    config: DatabaseConfig,
    db: Option<Database>,
    pub device: Uuid,
    /// Received changes a constraint refused, offered again with the next
    /// batch, as the apply contract asks of a consumer: a row whose NOT
    /// NULL cells were last written in different transactions can arrive
    /// across several pages, and only the batch holding them all creates it.
    held: RefCell<Vec<ColumnChange>>,
}

impl Replica {
    pub fn open() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let device = Uuid::new_v4();
        let mut migrations = BTreeMap::new();
        for (name, sql) in MIGRATIONS {
            migrations.insert(MigrationName::from(name), sql.to_string());
        }
        let config = DatabaseConfig {
            path: dir.path().join("replica.db"),
            key: SqlCipherKey::new("sync-model-key"),
            create_if_missing: true,
            bootstrap: Arc::new(StaticDeviceId(device)),
            signature_provider: Arc::new(TestSigner::new("vault")),
            migration_source: Arc::new(StaticMigrationSource(migrations)),
            trigger_version: DEFAULT_TRIGGER_VERSION,
            max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
            max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
            hold_limits: haex_crdt::HoldLimits::default(),
            hold_policy: std::sync::Arc::new(haex_crdt::NoHoldPolicy),
        };
        let db = Database::open(config.clone()).expect("open replica");
        Replica {
            _dir: dir,
            config,
            db: Some(db),
            device,
            held: RefCell::default(),
        }
    }

    fn db(&self) -> &Database {
        self.db.as_ref().expect("replica is open")
    }

    /// Closes the store and opens it again from disk, as an app restart does.
    pub fn restart(&mut self) {
        drop(self.db.take());
        self.db = Some(Database::open(self.config.clone()).expect("reopen replica"));
    }

    /// Runs `ops` as one local transaction.
    pub fn write(&self, ops: &[Op]) {
        self.db()
            .write(|tx| {
                for op in ops {
                    let (sql, params) = op.sql();
                    let params: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
                    tx.execute(sql, &params)?;
                }
                Ok(())
            })
            .unwrap_or_else(|err| panic!("local write {ops:?} failed: {err}"));
    }

    /// Own relay uploads scan dirty tables. Peer exchange scans every table,
    /// including the delete log, because remote apply does not mark received
    /// tables dirty for another peer to forward.
    pub fn changes(&self, after_hlc: Option<&str>, own_only: bool) -> Vec<ColumnChange> {
        let db = self.db();
        let tables = if own_only {
            db.scan_dirty_tables().expect("scan dirty tables")
        } else {
            ["notes", "tags", "haex_deleted_rows"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        };
        tables
            .iter()
            .flat_map(|table| {
                let filters = ScanFilters {
                    origin_node: own_only.then_some(self.device),
                    ..ScanFilters::default()
                };
                db.scan_table_for_local_changes(table, after_hlc, filters)
                    .unwrap_or_else(|err| panic!("scan `{table}` failed: {err}"))
            })
            .collect()
    }

    /// Applies `changes` together with the changes held from earlier
    /// batches, and holds what a constraint refuses this time.
    pub fn apply(&self, changes: Vec<ColumnChange>) {
        let mut batch = self.held.take();
        batch.extend(changes);
        if batch.is_empty() {
            return;
        }
        let outcome = self
            .db()
            .apply_remote_changes(batch.clone())
            .unwrap_or_else(|err| panic!("applying {batch:#?} failed: {err}"));
        let held = outcome
            .skipped
            .iter()
            .filter(|skipped| matches!(skipped.reason, SkipReason::Constraint(_)))
            .map(|skipped| batch[skipped.input_index].clone())
            .collect();
        self.held.replace(held);
    }

    /// Every change this replica offers whose signature does not verify for
    /// the vault, or whose HLC is not in `written`: neither may exist
    /// (spec 003, SC-003, SC-006).
    pub fn unsigned_or_invented(&self, written: &HashSet<String>) -> Vec<ColumnChange> {
        let signer = TestSigner::new("vault");
        self.changes(None, false)
            .into_iter()
            .filter(|change| {
                let verifies = change.sig.as_ref().is_some_and(|sig| {
                    signer.verify_column(&column_sig_preimage(change), sig) == Verdict::Valid
                });
                !verifies || !written.contains(&change.hlc_timestamp)
            })
            .collect()
    }

    /// True while a change waits for the rest of its row.
    pub fn holds_changes(&self) -> bool {
        !self.held.borrow().is_empty()
    }

    pub fn state(&self) -> State {
        let select = |sql: &str| -> Vec<(String, Value, Value)> {
            self.db()
                .read(|ro| {
                    ro.query_map(sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                        .map_err(haex_crdt::Error::from)
                })
                .expect("read rows")
        };
        State::from_rows(select(SELECT_NOTES), select(SELECT_TAGS))
    }
}
