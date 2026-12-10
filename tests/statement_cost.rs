//! Cost of the statements of one large write transaction (spec 006,
//! SC-001). Ignored by default: run it in release mode.
//!
//! Every statement once copied all columns the transaction had stamped and
//! not yet signed, so a statement late in a large transaction cost more than
//! an early one. The test writes 3000 rows, each inserted and then updated,
//! in one transaction and compares the first 500 rows with the last 500.
//!
//! ```sh
//! cargo test --release --features test-support --test statement_cost -- --ignored --nocapture
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use haex_crdt::rusqlite::params;
use haex_crdt::{
    Database, DatabaseConfig, MigrationName, SqlCipherKey, StaticDeviceId, StaticMigrationSource,
    TestSigner, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

const ROWS: usize = 3_000;
const SLICE: usize = 500;

fn open(dir: &TempDir) -> Database {
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_items"),
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT, b TEXT, c TEXT);".to_string(),
    );
    Database::open(DatabaseConfig {
        path: dir.path().join("cost.db"),
        key: SqlCipherKey::new("cost"),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(Uuid::new_v4())),
        signature_provider: Arc::new(TestSigner::new("cost")),
        migration_source: Arc::new(StaticMigrationSource(migrations)),
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: Arc::new(haex_crdt::NoHoldPolicy),
    })
    .unwrap()
}

#[test]
#[ignore = "a cost measurement: run it in release mode, see the module docs"]
fn a_late_statement_of_a_large_transaction_costs_what_an_early_one_does() {
    let dir = TempDir::new().unwrap();
    let db = open(&dir);
    let mut slices: Vec<Duration> = Vec::new();
    db.write(|tx| {
        let mut started = Instant::now();
        for n in 0..ROWS {
            let id = format!("r{n}");
            tx.execute(
                "INSERT INTO items (id, a, b, c) VALUES (?1, 'x', 'y', 'z')",
                params![id],
            )?;
            tx.execute("UPDATE items SET a = 'w' WHERE id = ?1", params![id])?;
            if n % SLICE == SLICE - 1 {
                slices.push(started.elapsed());
                started = Instant::now();
            }
        }
        Ok(())
    })
    .unwrap();

    let first = slices[0];
    let last = slices[slices.len() - 1];
    eprintln!("first {SLICE} rows: {first:?}, last {SLICE} rows: {last:?}");
    assert!(
        last <= first * 2,
        "the last {SLICE} rows took {last:?}, more than twice the first {SLICE} ({first:?})"
    );
}
