//! Convergence with held changes (spec 002, SC-001): whatever order and
//! batch cuts a store receives another store's transaction groups in, and
//! wherever it runs that store's migrations in between, it ends equal to it
//! with nothing held.
//!
//! Each seed builds a random history on store B, scans it, and delivers its
//! groups to store A shuffled and cut into random batches. A failing seed is
//! printed; `CONVERGENCE_SEEDS` overrides the number of seeds (1,000).

#![cfg(feature = "raw-connection")]

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex};

use haex_crdt::crdt::columns::DELETED_ROWS_TABLE;
use haex_crdt::{
    column_sig_preimage, compare_hlc_strings, ColumnChange, Database, DatabaseConfig, HeldReason,
    MigrationName, MigrationSource, ScanFilters, SignatureProvider, SqlCipherKey, StaticDeviceId,
    TestSigner, Verdict, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT);",
);
const PRIO: (&str, &str) = (
    "0002_prio",
    "ALTER TABLE items ADD COLUMN prio INTEGER NOT NULL DEFAULT 0;",
);
const TAGS: (&str, &str) = (
    "0003_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, label TEXT NOT NULL);",
);
const TRANSACTIONS: usize = 40;

/// xorshift64*: small, seedable, good enough to shuffle a history.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

#[derive(Default)]
struct Source(Mutex<BTreeMap<MigrationName, String>>);

impl Source {
    fn add(&self, (name, sql): (&str, &str)) {
        self.0
            .lock()
            .unwrap()
            .insert(MigrationName::from(name), sql.to_string());
    }

    fn has(&self, name: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .contains_key(&MigrationName::from(name))
    }
}

impl MigrationSource for Source {
    fn load_migration(&self, name: &MigrationName) -> haex_crdt::Result<String> {
        Ok(self.0.lock().unwrap()[name].clone())
    }

    fn list_migrations(&self) -> haex_crdt::Result<Vec<MigrationName>> {
        Ok(self.0.lock().unwrap().keys().cloned().collect())
    }
}

fn open(path: &Path, source: Arc<Source>) -> Database {
    Database::open(DatabaseConfig {
        path: path.to_path_buf(),
        // A raw key skips the key derivation, which would dominate the run.
        key: SqlCipherKey::new(format!("x'{}'", "ab".repeat(32))),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(Uuid::new_v4())),
        signature_provider: Arc::new(TestSigner::new("vault")),
        migration_source: source,
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: Arc::new(haex_crdt::NoHoldPolicy),
    })
    .unwrap()
}

/// One random statement on B, given which rows are alive there.
fn statement(
    rng: &mut Rng,
    items: &mut BTreeSet<usize>,
    tags: &mut Option<BTreeSet<usize>>,
    prio: bool,
) -> String {
    let v = rng.next() % 1000;
    if let Some(tags) = tags.as_mut().filter(|_| rng.chance(30)) {
        let id = rng.below(4);
        return if !tags.contains(&id) {
            tags.insert(id);
            format!("INSERT INTO tags (id, label) VALUES ('t{id}', 'l{v}')")
        } else if rng.chance(30) {
            tags.remove(&id);
            format!("DELETE FROM tags WHERE id = 't{id}'")
        } else {
            format!("UPDATE tags SET label = 'l{v}' WHERE id = 't{id}'")
        };
    }
    let id = rng.below(6);
    if !items.contains(&id) {
        items.insert(id);
        return if prio {
            format!(
                "INSERT INTO items (id, title, body, prio) VALUES ('i{id}', 't{v}', 'b{v}', {v})"
            )
        } else {
            format!("INSERT INTO items (id, title, body) VALUES ('i{id}', 't{v}', 'b{v}')")
        };
    }
    match rng.below(if prio { 5 } else { 4 }) {
        0 => {
            items.remove(&id);
            format!("DELETE FROM items WHERE id = 'i{id}'")
        }
        1 => format!("UPDATE items SET body = 'b{v}' WHERE id = 'i{id}'"),
        2 | 3 => format!("UPDATE items SET title = 't{v}' WHERE id = 'i{id}'"),
        _ => format!("UPDATE items SET prio = {v} WHERE id = 'i{id}'"),
    }
}

/// B's random history, with both migrations at random points.
fn build_history(rng: &mut Rng, db: &Database, source: &Source) {
    let prio_at = rng.below(TRANSACTIONS);
    let tags_at = rng.below(TRANSACTIONS);
    let mut items = BTreeSet::new();
    let mut tags = None;
    for t in 0..TRANSACTIONS {
        if t == prio_at {
            source.add(PRIO);
            db.apply_migrations().unwrap();
        }
        if t == tags_at {
            source.add(TAGS);
            db.apply_migrations().unwrap();
            tags = Some(BTreeSet::new());
        }
        let prio = source.has(PRIO.0);
        let statements: Vec<String> = (0..1 + rng.below(3))
            .map(|_| statement(rng, &mut items, &mut tags, prio))
            .collect();
        db.write(|tx| {
            for sql in &statements {
                tx.execute(sql, &[])?;
            }
            Ok(())
        })
        .unwrap();
    }
}

/// B's synced state as transaction groups.
fn groups(db: &Database) -> Vec<Vec<ColumnChange>> {
    let mut changes: Vec<ColumnChange> = ["items", "tags", DELETED_ROWS_TABLE]
        .iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, None, ScanFilters::default())
                .unwrap()
        })
        .collect();
    changes.sort_by(|a, b| compare_hlc_strings(&a.hlc_timestamp, &b.hlc_timestamp));
    let mut groups: Vec<Vec<ColumnChange>> = Vec::new();
    for change in changes {
        match groups.last_mut() {
            Some(group) if group[0].hlc_timestamp == change.hlc_timestamp => group.push(change),
            _ => groups.push(vec![change]),
        }
    }
    groups
}

fn rows(db: &Database, sql: &str) -> Vec<Vec<String>> {
    db.with_connection(|conn| {
        let mut statement = conn.prepare(sql)?;
        let width = statement.column_count();
        let rows = statement
            .query_map([], |row| {
                (0..width)
                    .map(|i| {
                        row.get::<_, haex_crdt::rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect()
            })?
            .collect::<Result<Vec<Vec<String>>, _>>()?;
        Ok(rows)
    })
    .unwrap()
}

/// Runs one seed; returns the reasons A held groups for on the way.
fn run(seed: u64) -> BTreeSet<&'static str> {
    let mut rng = Rng::new(seed);
    let dir = TempDir::new().unwrap();
    let source_b = Arc::new(Source::default());
    source_b.add(ITEMS);
    let b = open(&dir.path().join("b.db"), source_b.clone());
    build_history(&mut rng, &b, &source_b);

    let mut delivery = groups(&b);
    let written: BTreeSet<String> = delivery
        .iter()
        .flatten()
        .map(|c| c.hlc_timestamp.clone())
        .collect();
    for i in (1..delivery.len()).rev() {
        delivery.swap(i, rng.below(i + 1));
    }

    let source_a = Arc::new(Source::default());
    source_a.add(ITEMS);
    let a = open(&dir.path().join("a.db"), source_a.clone());
    let mut pending: Vec<(&str, &str)> = vec![PRIO, TAGS];
    let mut reasons = BTreeSet::new();
    let mut delivery = delivery.into_iter().peekable();
    while delivery.peek().is_some() {
        if !pending.is_empty() && rng.chance(15) {
            source_a.add(pending.remove(rng.below(pending.len())));
            a.apply_migrations().unwrap();
        }
        let batch: Vec<ColumnChange> = delivery.by_ref().take(1 + rng.below(5)).flatten().collect();
        let outcome = a.apply_remote_changes(batch).unwrap();
        reasons.extend(outcome.groups.held.iter().map(|g| match g.reason {
            HeldReason::MissingTable(_) => "missing table",
            HeldReason::MissingColumn { .. } => "missing column",
            HeldReason::IncompleteRow { .. } => "incomplete row",
            _ => "other",
        }));
    }
    for migration in pending {
        source_a.add(migration);
    }
    a.apply_migrations().unwrap();
    a.retry_held().unwrap();

    assert!(a.held_groups().unwrap().is_empty(), "nothing stays held");
    for sql in [
        "SELECT id, title, body, prio FROM items ORDER BY id",
        "SELECT id, label FROM tags ORDER BY id",
    ] {
        assert_eq!(rows(&a, sql), rows(&b, sql), "{sql}");
    }
    // SC-003, SC-006: every value on A verifies, under an HLC B's writes made.
    let signer = TestSigner::new("vault");
    for change in groups(&a).into_iter().flatten() {
        let preimage = column_sig_preimage(&change);
        let sig = change.sig.as_ref().expect("a shipped change is signed");
        assert_eq!(signer.verify_column(&preimage, sig), Verdict::Valid);
        assert!(
            written.contains(&change.hlc_timestamp),
            "{} carries an HLC no write made",
            change.column_name
        );
    }
    reasons
}

#[test]
fn every_delivery_order_converges_with_nothing_held() {
    let seeds: u64 = std::env::var("CONVERGENCE_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000);
    let mut reasons = BTreeSet::new();
    for seed in 0..seeds {
        match catch_unwind(AssertUnwindSafe(|| run(seed))) {
            Ok(held) => reasons.extend(held),
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                panic!("seed {seed} does not converge: {message}");
            }
        }
    }
    // The histories must exercise what the test is about.
    if seeds >= 100 {
        for reason in ["missing table", "missing column", "incomplete row"] {
            assert!(
                reasons.contains(reason),
                "no seed held a group for a {reason}"
            );
        }
    }
}
