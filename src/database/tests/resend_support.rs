//! Helpers for the resend tests (spec 003, User Story 4): stores on one
//! schema, a relay that forwards each store's own changes by its delivery
//! cursor, and signature checks.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::signature::{SignatureProvider, TestSigner, Verdict};

pub(super) const NULLABLE: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
pub(super) const NOT_NULL: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL);",
);

pub(super) type Row = (String, Option<String>, Option<String>);

pub(super) fn open(schema: (&str, &str)) -> Database {
    Database::open(Fixture::with_source(source(&[schema])).config).unwrap()
}

pub(super) fn write(db: &Database, sql: &str) {
    db.write(|tx| tx.execute(sql, &[])).unwrap();
}

pub(super) fn rows(db: &Database) -> Vec<Row> {
    db.read(|ro| {
        ro.query_map("SELECT id, title, body FROM items ORDER BY id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(Error::from)
    })
    .unwrap()
}

/// What a store ships as its own: its writes and its resends, newer than
/// `after` by delivery HLC.
pub(super) fn own_changes(db: &Database, after: Option<&str>) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    db.scan_dirty_tables()
        .unwrap()
        .iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, after, filters)
                .unwrap()
        })
        .collect()
}

/// Every change a store holds for `items`, its own and the ones it applied.
pub(super) fn all_changes(db: &Database) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap()
}

/// The change of `column` among `changes` that is not a resend.
pub(super) fn written<'a>(changes: &'a [ColumnChange], column: &str) -> &'a ColumnChange {
    changes
        .iter()
        .find(|c| c.column_name == column && c.delivered_at.is_none())
        .unwrap_or_else(|| panic!("no write of `{column}`"))
}

/// Whether `change`'s signature verifies for the fixtures' vault.
pub(super) fn verifies(change: &ColumnChange) -> bool {
    let preimage = crate::crdt::apply::column_sig_preimage(change);
    let sig = change.sig.as_ref().expect("a shipped change is signed");
    TestSigner::new("vault").verify_column(&preimage, sig) == Verdict::Valid
}

/// A relay: each store uploads its own changes past its cursor, which is the
/// newest delivery HLC it uploaded, and downloads what the others uploaded
/// since its last download.
pub(super) struct Relay<'a> {
    stores: Vec<&'a Database>,
    log: Vec<(usize, ColumnChange)>,
    pushed: Vec<Option<String>>,
    pulled: Vec<usize>,
}

impl<'a> Relay<'a> {
    pub fn new(stores: &[&'a Database]) -> Self {
        Relay {
            stores: stores.to_vec(),
            log: Vec::new(),
            pushed: vec![None; stores.len()],
            pulled: vec![0; stores.len()],
        }
    }

    pub fn push(&mut self, store: usize) {
        let changes = own_changes(self.stores[store], self.pushed[store].as_deref());
        if let Some(newest) = crate::hlc_max(changes.iter().map(ColumnChange::delivery_hlc)) {
            self.pushed[store] = Some(newest.to_string());
        }
        self.log.extend(changes.into_iter().map(|c| (store, c)));
    }

    pub fn pull(&mut self, store: usize) {
        let batch: Vec<ColumnChange> = self.log[self.pulled[store]..]
            .iter()
            .filter(|(from, _)| *from != store)
            .map(|(_, change)| change.clone())
            .collect();
        self.pulled[store] = self.log.len();
        if !batch.is_empty() {
            self.stores[store].apply_remote_changes(batch).unwrap();
        }
    }

    /// Pushes and pulls everyone in rounds until a round uploads nothing.
    pub fn settle(&mut self) {
        for _ in 0..6 {
            let before = self.log.len();
            for store in 0..self.stores.len() {
                self.push(store);
            }
            if self.log.len() == before && self.pulled.iter().all(|p| *p == self.log.len()) {
                return;
            }
            for store in 0..self.stores.len() {
                self.pull(store);
            }
        }
        panic!("the relay did not go quiet");
    }
}

/// Store `a` seeds row `a` and every other store applies it.
pub(super) fn seeded(schema: (&str, &str), count: usize) -> Vec<Database> {
    let stores: Vec<Database> = (0..count).map(|_| open(schema)).collect();
    write(
        &stores[0],
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    let seed = own_changes(&stores[0], None);
    for store in &stores[1..] {
        store.apply_remote_changes(seed.clone()).unwrap();
    }
    stores
}
