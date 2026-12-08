//! Cost of one bulk local write (spec 003, SC-005). Ignored by default: run
//! it in release mode and compare with `specs/003-signed-changes/cost.md`.
//!
//! The crate's own cost of signing is the difference between a write
//! through a provider that returns constant bytes, so the provider costs
//! about nothing, and the same write with signing switched off. The two
//! alternate, run by run, so a change in machine load hits both alike.
//!
//! ```sh
//! cargo test --release --test sign_cost -- --ignored --nocapture
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use haex_crdt::rusqlite::ToSql;
use haex_crdt::{
    disable_signing_for_cost_measurement, AuthorId, Database, DatabaseConfig, MigrationName,
    SignatureProvider, SqlCipherKey, StaticDeviceId, StaticMigrationSource, TestSigner, Verdict,
    DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

const ROWS: usize = 10_000;
const COLUMNS: usize = 10;
const RUNS: usize = 15;

/// The signing switch is process-wide, and the test harness runs tests in
/// parallel: each measurement holds this lock, so none times a write the
/// other has switched off.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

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

/// Signs every column with the same 64 bytes: a provider that costs about
/// nothing, so what remains is the crate's own work.
struct ConstantBytes;

impl SignatureProvider for ConstantBytes {
    fn sign_column(&self, _preimage: &[u8]) -> haex_crdt::Result<Vec<u8>> {
        Ok(vec![0xA5; 64])
    }
    fn verify_column(&self, _preimage: &[u8], _sig: &serde_json::Value) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

#[test]
#[ignore = "measurement; run in release mode with --ignored --nocapture"]
fn bulk_write_cost() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let runs: Vec<Duration> = (0..RUNS)
        .map(|_| one_run(Arc::new(TestSigner::new("vault"))))
        .collect();
    let fastest = runs.iter().min().copied().unwrap();
    println!(
        "bulk write of {ROWS} rows x {COLUMNS} columns, test signer: fastest {fastest:?}, median {:?}",
        median(runs)
    );
}

/// Switches signing back on when dropped, also by a panic, before the
/// next measurement takes the lock.
struct SigningBackOn;

impl Drop for SigningBackOn {
    fn drop(&mut self) {
        disable_signing_for_cost_measurement(false);
    }
}

/// SC-005: signing through a free provider against signing switched off,
/// in alternating runs.
#[test]
#[ignore = "measurement; run in release mode with --ignored --nocapture"]
fn signing_overhead() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let _back_on = SigningBackOn;
    let mut signed = Vec::with_capacity(RUNS);
    let mut unsigned = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        disable_signing_for_cost_measurement(true);
        unsigned.push(one_run(Arc::new(ConstantBytes)));
        disable_signing_for_cost_measurement(false);
        signed.push(one_run(Arc::new(ConstantBytes)));
    }
    let (signed_min, unsigned_min) = (
        *signed.iter().min().unwrap(),
        *unsigned.iter().min().unwrap(),
    );
    let (signed_median, unsigned_median) = (median(signed), median(unsigned));
    let ratio = |a: Duration, b: Duration| a.as_secs_f64() / b.as_secs_f64() - 1.0;
    println!(
        "signing off: fastest {unsigned_min:?}, median {unsigned_median:?}\n\
         signing on (constant bytes): fastest {signed_min:?}, median {signed_median:?}\n\
         overhead: fastest {:+.1}%, median {:+.1}%",
        100.0 * ratio(signed_min, unsigned_min),
        100.0 * ratio(signed_median, unsigned_median),
    );
}
