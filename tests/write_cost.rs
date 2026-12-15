//! Cost of a bulk write of mixed statements (spec 009, SC-001, SC-002,
//! SC-005). Ignored by default: run it in release mode and compare with
//! `specs/009-write-statement-cost/research.md`.
//!
//! The workload is the one of the spec: 2000 contact-like records in one
//! transaction, per record one `SELECT` by id, one `INSERT` of 8 columns
//! and three `INSERT`s of 5 columns, 38,000 signed columns in all. It runs
//! with a provider that costs about nothing and with one that costs about
//! 13 µs per column, the cost of an Ed25519 signature. A third measurement
//! writes the same records in 2000 transactions of one record each.
//!
//! ```sh
//! cargo test --release --features test-support --test write_cost -- --ignored --nocapture
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use haex_crdt::rusqlite::ToSql;
use haex_crdt::{
    AuthorId, Database, DatabaseConfig, MigrationName, SignatureProvider, SqlCipherKey,
    StaticDeviceId, StaticMigrationSource, Verdict, DEFAULT_TRIGGER_VERSION,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use uuid::Uuid;

const RECORDS: usize = 2000;
const RUNS: usize = 5;
const SIGNATURE_COST: Duration = Duration::from_micros(13);

/// The measurements run one after the other, so that none of them shares
/// the machine with another.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn config(path: PathBuf, provider: Arc<dyn SignatureProvider>) -> DatabaseConfig {
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_contacts"),
        "CREATE TABLE contacts (id TEXT PRIMARY KEY NOT NULL, display_name TEXT, \
         given_name TEXT, family_name TEXT, organization TEXT, title TEXT, note TEXT, \
         birthday TEXT);"
            .to_string(),
    );
    migrations.insert(
        MigrationName::from("0002_contact_fields"),
        "CREATE TABLE contact_fields (id TEXT PRIMARY KEY NOT NULL, contact_id TEXT, \
         kind TEXT, value TEXT, position INTEGER);"
            .to_string(),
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

const SELECT_CONTACT: &str = "SELECT id FROM contacts WHERE id = ?1";
const INSERT_CONTACT: &str = "INSERT INTO contacts (id, display_name, given_name, family_name, \
     organization, title, note, birthday) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
const INSERT_FIELD: &str = "INSERT INTO contact_fields (id, contact_id, kind, value, position) \
     VALUES (?1, ?2, ?3, ?4, ?5)";

/// Writes record `n` in `tx`: the statements of one contact.
fn write_record(tx: &mut haex_crdt::CrdtTransaction<'_>, n: usize) -> haex_crdt::Result<()> {
    let id = format!("contact-{n}");
    let existing: Option<String> = tx.query_row(SELECT_CONTACT, &[&id], |row| row.get(0))?;
    assert!(existing.is_none());
    let values: Vec<String> = (1..8).map(|c| format!("value {n}/{c}")).collect();
    let mut params: Vec<&dyn ToSql> = vec![&id];
    params.extend(values.iter().map(|v| v as &dyn ToSql));
    tx.execute(INSERT_CONTACT, &params)?;
    for (position, kind) in ["email", "phone", "address"].iter().enumerate() {
        let field_id = format!("{id}-{kind}");
        let value = format!("{kind} of {n}");
        let position = position as i64;
        tx.execute(INSERT_FIELD, &[&field_id, &id, kind, &value, &position])?;
    }
    Ok(())
}

/// Time of all records in one transaction, into a fresh store.
fn one_transaction(provider: Arc<dyn SignatureProvider>) -> Duration {
    let dir = TempDir::new().unwrap();
    let db = Database::open(config(dir.path().join("cost.db"), provider)).unwrap();
    let start = Instant::now();
    db.write(|tx| (0..RECORDS).try_for_each(|n| write_record(tx, n)))
        .unwrap();
    start.elapsed()
}

/// Time of one transaction per record, into a fresh store.
fn one_transaction_per_record(provider: Arc<dyn SignatureProvider>) -> Duration {
    let dir = TempDir::new().unwrap();
    let db = Database::open(config(dir.path().join("cost.db"), provider)).unwrap();
    let start = Instant::now();
    for n in 0..RECORDS {
        db.write(|tx| write_record(tx, n)).unwrap();
    }
    start.elapsed()
}

fn report(label: &str, runs: Vec<Duration>) {
    let mut runs = runs;
    runs.sort();
    println!(
        "{label}: fastest {:?}, median {:?}",
        runs[0],
        runs[runs.len() / 2]
    );
}

/// Signs every column with the same 64 bytes: costs about nothing.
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

/// Signs a column by hashing its preimage `rounds` times: a provider of a
/// fixed cost per column, without a signature crate.
struct CostlySigner {
    rounds: usize,
}

impl CostlySigner {
    /// A signer whose `sign_column` takes about [`SIGNATURE_COST`] on this
    /// machine.
    fn calibrated() -> Self {
        let probe = CostlySigner { rounds: 10_000 };
        let start = Instant::now();
        probe.sign_column(&[0x5A; 200]).unwrap();
        let per_round = start.elapsed().as_secs_f64() / 10_000.0;
        let rounds = (SIGNATURE_COST.as_secs_f64() / per_round).round().max(1.0) as usize;
        CostlySigner { rounds }
    }
}

impl SignatureProvider for CostlySigner {
    fn sign_column(&self, preimage: &[u8]) -> haex_crdt::Result<Vec<u8>> {
        let mut digest = Sha256::digest(preimage);
        for _ in 1..self.rounds {
            digest = Sha256::digest(digest);
        }
        Ok([digest.as_slice(), digest.as_slice()].concat())
    }
    fn verify_column(&self, _preimage: &[u8], _sig: &serde_json::Value) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

/// SC-001 and SC-002: the workload in one transaction, with a free and a
/// costly provider.
#[test]
#[ignore = "measurement; run in release mode with --ignored --nocapture"]
fn bulk_write_of_mixed_statements() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let free = (0..RUNS)
        .map(|_| one_transaction(Arc::new(ConstantBytes)))
        .collect();
    report(
        &format!("{RECORDS} records in one transaction, free signer"),
        free,
    );
    let costly = Arc::new(CostlySigner::calibrated());
    let costly = (0..RUNS).map(|_| one_transaction(costly.clone())).collect();
    report(
        &format!("{RECORDS} records in one transaction, signer of {SIGNATURE_COST:?} per column"),
        costly,
    );
}

/// SC-005: one transaction per record is not slower than before.
#[test]
#[ignore = "measurement; run in release mode with --ignored --nocapture"]
fn one_record_per_transaction() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let runs = (0..RUNS)
        .map(|_| one_transaction_per_record(Arc::new(ConstantBytes)))
        .collect();
    report(
        &format!("{RECORDS} records in one transaction each, free signer"),
        runs,
    );
}
