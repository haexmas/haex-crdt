//! Cost of one bulk local write (spec 003, SC-005). Ignored by default: run
//! it in release mode and compare with `specs/003-signed-changes/cost.md`.
//!
//! ```sh
//! cargo test --release --test sign_cost -- --ignored --nocapture
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use haex_crdt::rusqlite::ToSql;
use haex_crdt::{
    Database, DatabaseConfig, MigrationName, NoopSignatureProvider, SignatureProvider,
    SqlCipherKey, StaticDeviceId, StaticMigrationSource, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

const ROWS: usize = 10_000;
const COLUMNS: usize = 10;
const RUNS: usize = 15;

fn config(path: PathBuf, provider: Arc<dyn SignatureProvider>) -> DatabaseConfig {
    let columns: String = (0..COLUMNS).map(|c| format!(", c{c} TEXT")).collect();
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_items"),
        format!("CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL{columns});"),
    );
    DatabaseConfig {
        path,
        key: SqlCipherKey::new("cost"),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(Uuid::new_v4())),
        signature_provider: provider,
        migration_source: Arc::new(StaticMigrationSource(migrations)),
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: Arc::new(haex_crdt::NoHoldPolicy),
    }
}

/// Time of one transaction writing `ROWS` rows of `COLUMNS` columns into a
/// fresh store.
fn one_run(provider: Arc<dyn SignatureProvider>) -> Duration {
    let dir = TempDir::new().unwrap();
    let db = Database::open(config(dir.path().join("cost.db"), provider)).unwrap();
    let names: String = (0..COLUMNS).map(|c| format!(", c{c}")).collect();
    let marks: String = (0..COLUMNS).map(|c| format!(", ?{}", c + 2)).collect();
    let sql = format!("INSERT INTO items (id{names}) VALUES (?1{marks})");
    let start = Instant::now();
    db.write(|tx| {
        for row in 0..ROWS {
            let values = std::iter::once(format!("item-{row}"))
                .chain((0..COLUMNS).map(|c| format!("value {row}/{c}")));
            let values: Vec<String> = values.collect();
            let params: Vec<&dyn ToSql> = values.iter().map(|v| v as &dyn ToSql).collect();
            tx.execute(&sql, &params)?;
        }
        Ok(())
    })
    .unwrap();
    start.elapsed()
}

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

#[test]
#[ignore = "measurement; run in release mode with --ignored --nocapture"]
fn bulk_write_cost() {
    let runs: Vec<Duration> = (0..RUNS)
        .map(|_| one_run(Arc::new(NoopSignatureProvider)))
        .collect();
    let fastest = runs.iter().min().copied().unwrap();
    println!(
        "bulk write of {ROWS} rows x {COLUMNS} columns: fastest {fastest:?}, median {:?}",
        median(runs)
    );
}
