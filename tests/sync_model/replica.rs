//! One replica of the model: a SQLCipher store on its own file, reopened in
//! place on a restart, with the operations a sync transport needs.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use haex_crdt::rusqlite::ToSql;
use haex_crdt::{
    column_sig_preimage, ColumnChange, Database, DatabaseConfig, MigrationName, ScanFilters,
    SignatureProvider, SqlCipherKey, StaticDeviceId, StaticMigrationSource, TestSigner, Verdict,
    DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

use crate::ops::Op;
use crate::schema::{values, State, MIGRATIONS, TABLES};

pub struct Replica {
    _dir: TempDir,
    config: DatabaseConfig,
    db: Option<Database>,
    pub device: Uuid,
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
    /// including the delete log and the conflict table, because remote apply
    /// does not mark received tables dirty for another peer to forward.
    pub fn changes(&self, after_hlc: Option<&str>, own_only: bool) -> Vec<ColumnChange> {
        let db = self.db();
        let tables = if own_only {
            db.scan_dirty_tables().expect("scan dirty tables")
        } else {
            TABLES
                .iter()
                .map(|(table, _)| *table)
                .chain(["haex_deleted_rows", "haex_conflicts"])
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

    /// Applies `changes`. The store holds what cannot apply yet by itself
    /// and retries it with every later batch; nothing is refused, since the
    /// model stays far below the hold limits.
    pub fn apply(&self, changes: Vec<ColumnChange>) {
        if changes.is_empty() {
            return;
        }
        let outcome = self
            .db()
            .apply_remote_changes(changes.clone())
            .unwrap_or_else(|err| panic!("applying {changes:#?} failed: {err}"));
        assert_eq!(
            outcome.report.refused, 0,
            "a hold limit refused part of {changes:#?}"
        );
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

    /// The `UNIQUE` clears this store wrote, as the note's row key and the
    /// clear's HLC: its own `NULL` slugs. A clear is a write of the store the
    /// crate makes while it applies (spec 004), so no step of the scenario
    /// records it.
    pub fn clears(&self) -> Vec<(String, String)> {
        let filters = ScanFilters {
            origin_node: Some(self.device),
            ..ScanFilters::default()
        };
        self.db()
            .scan_table_for_local_changes("notes", None, filters)
            .expect("scan notes")
            .into_iter()
            .filter(|c| c.column_name == "slug" && c.value.is_null() && c.delivered_at.is_none())
            .map(|c| (c.row_pks, c.hlc_timestamp))
            .collect()
    }

    /// The HLCs of the merges this store wrote: like a clear, a merge is a
    /// write the crate makes while it applies (spec 011). One stamp covers a
    /// merge's deletes, which name the survivor in `merged_into`, and the
    /// references it rewrote; a store that merges on a received delete
    /// writes only the rewritten references.
    pub fn merge_writes(&self) -> Vec<String> {
        let filters = ScanFilters {
            origin_node: Some(self.device),
            ..ScanFilters::default()
        };
        let db = self.db();
        let deletes = db
            .scan_table_for_local_changes("haex_deleted_rows", None, filters)
            .expect("scan the delete log")
            .into_iter()
            .filter(|c| c.column_name == "merged_into" && !c.value.is_null());
        let references = db
            .scan_table_for_local_changes("notes", None, filters)
            .expect("scan notes")
            .into_iter()
            .filter(|c| c.column_name == "contact_id");
        deletes
            .chain(references)
            .filter(|c| c.delivered_at.is_none())
            .map(|c| c.hlc_timestamp)
            .collect()
    }

    /// Every note that refers to a contact absent here that a merge's
    /// delete names as merged, as the note's id and the merged contact's id.
    pub fn references_to_merged(&self) -> Vec<(String, String)> {
        self.db()
            .read(|ro| {
                ro.query_map(
                    "SELECT DISTINCT n.id, n.contact_id FROM notes n JOIN haex_deleted_rows d \
                     ON d.table_name = 'contacts' AND d.merged_into IS NOT NULL \
                     AND d.row_pks = json_object('id', n.contact_id) \
                     WHERE NOT EXISTS (SELECT 1 FROM contacts c WHERE c.id = n.contact_id)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(haex_crdt::Error::from)
            })
            .expect("read references to merged contacts")
    }

    /// Every conflict this store holds, open or resolved, as its key, the
    /// winning row and the displaced cells (spec 011).
    pub fn conflicts(&self) -> Vec<[String; 7]> {
        self.db()
            .read(|ro| {
                ro.query_map(
                    "SELECT table_name, index_name, loser_pks, claim_hlc, claim_digest, winner_pks, displaced \
                     FROM haex_conflicts ORDER BY table_name, index_name, loser_pks, claim_hlc, claim_digest",
                    [],
                    |row| {
                        Ok([
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ])
                    },
                )
                .map_err(haex_crdt::Error::from)
            })
            .expect("read conflicts")
    }

    /// The transaction groups the store still holds back.
    pub fn held(&self) -> Vec<haex_crdt::HeldGroup> {
        self.db().held_groups().expect("held groups")
    }

    /// Retries changes that local writes may have made applicable.
    pub fn retry_held(&self) {
        self.db().retry_held().expect("retry held groups");
    }

    pub fn state(&self) -> State {
        let db = self.db();
        State(
            TABLES
                .iter()
                .map(|(table, sql)| {
                    let rows = db
                        .read(|ro| {
                            ro.query_map(sql, [], values)
                                .map_err(haex_crdt::Error::from)
                        })
                        .expect("read rows");
                    (*table, rows)
                })
                .collect(),
        )
    }
}
