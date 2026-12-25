//! Helpers for the held-change tests (spec 002): a migration source that can
//! grow, two stores, groups by HLC, and the accounting check of SC-004.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::super::*;
use super::Fixture;
use crate::crdt::apply::ApplyOutcome;
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::migration::{MigrationName, MigrationSource};

/// A migration source a test adds migrations to after open, so
/// `apply_migrations` has something new to run.
#[derive(Default)]
pub(super) struct GrowingSource(Mutex<BTreeMap<MigrationName, String>>);

impl GrowingSource {
    pub fn with(entries: &[(&str, &str)]) -> Arc<Self> {
        let source = Arc::new(Self::default());
        for (name, sql) in entries {
            source.add(name, sql);
        }
        source
    }

    pub fn add(&self, name: &str, sql: &str) {
        self.0
            .lock()
            .unwrap()
            .insert(MigrationName::from(name), sql.to_string());
    }
}

impl MigrationSource for GrowingSource {
    fn load_migration(&self, name: &MigrationName) -> crate::Result<String> {
        Ok(self.0.lock().unwrap()[name].clone())
    }

    fn list_migrations(&self) -> crate::Result<Vec<MigrationName>> {
        Ok(self.0.lock().unwrap().keys().cloned().collect())
    }
}

/// A store on `source`, kept with its fixture so the file outlives it.
pub(super) struct Store {
    pub db: Database,
    pub fx: Fixture,
}

pub(super) fn store(source: Arc<dyn MigrationSource>) -> Store {
    store_with(source, |_| {})
}

pub(super) fn store_with(
    source: Arc<dyn MigrationSource>,
    configure: impl FnOnce(&mut DatabaseConfig),
) -> Store {
    let mut fx = Fixture::with_source(source);
    configure(&mut fx.config);
    Store {
        db: Database::open(fx.config.clone()).unwrap(),
        fx,
    }
}

impl Store {
    pub fn write(&self, sql: &str) {
        self.db.write(|tx| tx.execute(sql, &[])).unwrap();
    }

    pub fn count(&self, sql: &str) -> i64 {
        self.db
            .with_locked_conn(|conn| conn.query_row(sql, [], |r| r.get(0)).map_err(Error::from))
            .unwrap()
    }

    pub fn text(&self, sql: &str) -> Option<String> {
        self.db
            .with_locked_conn(|conn| conn.query_row(sql, [], |r| r.get(0)).map_err(Error::from))
            .unwrap()
    }

    /// Every change of `tables`, as transaction groups in HLC order.
    pub fn groups(&self, tables: &[&str]) -> Vec<Vec<ColumnChange>> {
        let mut changes: Vec<ColumnChange> = tables
            .iter()
            .flat_map(|table| {
                self.db
                    .scan_table_for_local_changes(table, None, ScanFilters::default())
                    .unwrap()
            })
            .collect();
        changes.sort_by(|a, b| crate::compare_hlc_strings(&a.hlc_timestamp, &b.hlc_timestamp));
        let mut groups: Vec<Vec<ColumnChange>> = Vec::new();
        for change in changes {
            match groups.last_mut() {
                Some(group) if group[0].hlc_timestamp == change.hlc_timestamp => group.push(change),
                _ => groups.push(vec![change]),
            }
        }
        groups
    }

    pub fn held(&self) -> Vec<crate::HeldGroup> {
        self.db.held_groups().unwrap()
    }
}

/// SC-004: every change the call was given, from the batch and from the
/// held groups it retried, is applied, skipped, held, discarded or refused.
pub(super) fn assert_accounted(outcome: &ApplyOutcome, batch: usize, retried: usize) {
    let r = &outcome.report;
    let skipped = r.skipped_stale
        + r.skipped_shadowed_by_delete
        + r.skipped_missing_crdt_metadata
        + r.skipped_invalid_row_identity
        + r.skipped_no_sync_column
        + r.skipped_dropped_column
        + r.skipped_reserved_column
        + r.skipped_delete_target_newer
        + r.skipped_policy
        + r.skipped_constraint
        + r.skipped_superseded_in_batch;
    assert_eq!(
        r.applied + skipped + r.held + r.discarded + r.refused,
        batch + retried,
        "every change is accounted for: {r:?}"
    );
}

pub(super) fn flat(groups: &[Vec<ColumnChange>]) -> Vec<ColumnChange> {
    groups.iter().flatten().cloned().collect()
}
