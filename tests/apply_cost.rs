//! Cost of one `apply_remote_changes` call when every group applies
//! (spec 002, SC-003). Ignored by default: run it in release mode and compare
//! with the baseline in `specs/002-held-changes/cost.md`.
//!
//! ```sh
//! cargo test --release --features raw-connection --test apply_cost -- --ignored --nocapture
//! ```

#![cfg(feature = "raw-connection")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use haex_crdt::rusqlite::params;
use haex_crdt::{
    ColumnChange, Database, DatabaseConfig, MigrationName, NoopSignatureProvider, ScanFilters,
    SqlCipherKey, StaticDeviceId, StaticMigrationSource, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

const BATCHES: usize = 200;
const GROUPS_PER_BATCH: usize = 50;
const RUNS: usize = 15;

fn config(path: PathBuf) -> DatabaseConfig {
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_items"),
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT);"
            .to_string(),
    );
    DatabaseConfig {
        path,
        key: SqlCipherKey::new("cost"),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(Uuid::new_v4())),
        signature_provider: Arc::new(NoopSignatureProvider),
        migration_source: Arc::new(StaticMigrationSource(migrations)),
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: std::sync::Arc::new(haex_crdt::NoHoldPolicy),
    }
}

/// One transaction per group: `BATCHES * GROUPS_PER_BATCH` inserts on a
/// fresh store, scanned back in HLC order.
fn history(dir: &TempDir) -> Vec<Vec<ColumnChange>> {
    let source = Database::open(config(dir.path().join("source.db"))).unwrap();
    for i in 0..BATCHES * GROUPS_PER_BATCH {
        source
            .write(|tx| {
                tx.execute(
                    "INSERT INTO items (id, title, body) VALUES (?1, ?2, ?3)",
                    params![format!("item-{i}"), format!("title {i}"), "body"],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let changes = source
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    let mut groups: Vec<Vec<ColumnChange>> = Vec::new();
    for change in changes {
        match groups.last_mut() {
            Some(group) if group[0].hlc_timestamp == change.hlc_timestamp => group.push(change),
            _ => groups.push(vec![change]),
        }
    }
    groups
}

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

#[test]
#[ignore = "timing; run in release mode, see the module docs"]
fn apply_cost_when_everything_applies() {
    let dir = TempDir::new().unwrap();
    let groups = history(&dir);
    assert_eq!(groups.len(), BATCHES * GROUPS_PER_BATCH);

    let mut per_call = Vec::new();
    for run in 0..RUNS {
        let target = Database::open(config(dir.path().join(format!("target-{run}.db")))).unwrap();
        let mut calls = Vec::with_capacity(BATCHES);
        for batch in groups.chunks(GROUPS_PER_BATCH) {
            let changes: Vec<ColumnChange> = batch.iter().flatten().cloned().collect();
            let started = Instant::now();
            target.apply_remote_changes(changes).unwrap();
            calls.push(started.elapsed());
        }
        per_call.push(median(calls));
    }
    // The minimum of the per-run medians is the least disturbed by other
    // load on the machine; the median of them is printed for comparison.
    let fastest = *per_call.iter().min().unwrap();
    println!(
        "time per apply call ({BATCHES} batches of {GROUPS_PER_BATCH} groups, {RUNS} runs): \
         fastest run median {fastest:?}, median of run medians {:?}",
        median(per_call)
    );
}
