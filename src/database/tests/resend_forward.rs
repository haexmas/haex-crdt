//! Resent values between more than two stores (spec 014, US4): a store that
//! takes one in passes it on, so it reaches stores the resending one never
//! meets, and the exchange ends once all hold the same.

use super::super::*;
use super::held_support::{store, GrowingSource, Store};
use super::resend_support::{own_changes, verifies};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const UPPER: (&str, &str) = ("0002_upper", "UPDATE items SET title = upper(title);");

/// Stores that only hear from the neighbours a link names. Each link keeps
/// its own cursor: the newest delivery of the store it reads.
struct Net {
    stores: Vec<Store>,
    links: Vec<(usize, usize, Option<String>)>,
}

impl Net {
    fn new(stores: Vec<Store>, links: &[(usize, usize)]) -> Self {
        let links = links.iter().map(|(from, to)| (*from, *to, None)).collect();
        Net { stores, links }
    }

    /// Runs every link once; returns the changes sent.
    fn round(&mut self) -> usize {
        let mut sent = 0;
        for (from, to, cursor) in &mut self.links {
            let changes = own_changes(&self.stores[*from].db, cursor.as_deref());
            if let Some(newest) = crate::hlc_max(changes.iter().map(ColumnChange::delivery_hlc)) {
                *cursor = Some(newest.to_string());
            }
            sent += changes.len();
            if !changes.is_empty() {
                self.stores[*to].db.apply_remote_changes(changes).unwrap();
            }
        }
        sent
    }

    fn settle(&mut self) {
        for _ in 0..8 {
            if self.round() == 0 {
                return;
            }
        }
        panic!("the stores never stop sending");
    }

    fn titles(&self) -> Vec<Option<String>> {
        self.stores
            .iter()
            .map(|s| s.text("SELECT title FROM items WHERE id = 'a'"))
            .collect()
    }
}

/// Stores that hold row `a`, and are past it, on one growing schema; the
/// first store's is returned to migrate it alone.
fn stores(count: usize) -> (Vec<Store>, std::sync::Arc<GrowingSource>) {
    let first = GrowingSource::with(&[ITEMS]);
    let mut stores = vec![store(first.clone())];
    stores[0].write("INSERT INTO items (id, title, body) VALUES ('a', 'old', 'b')");
    let seed = own_changes(&stores[0].db, None);
    for _ in 1..count {
        let next = store(GrowingSource::with(&[ITEMS]));
        next.db.apply_remote_changes(seed.clone()).unwrap();
        stores.push(next);
    }
    (stores, first)
}

fn upper(db: &Database, source: &GrowingSource) {
    source.add(UPPER.0, UPPER.1);
    db.apply_migrations().unwrap();
}

#[test]
fn a_resend_reaches_a_store_that_never_meets_the_first() {
    let (stores, source) = stores(3);
    let mut line = Net::new(stores, &[(0, 1), (1, 0), (1, 2), (2, 1)]);
    line.settle();
    upper(&line.stores[0].db, &source);

    line.settle();

    assert_eq!(line.titles(), vec![Some("OLD".to_string()); 3]);
    let last = line.stores[2]
        .db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    assert!(last.iter().all(verifies));
}

#[test]
fn a_ring_of_stores_goes_quiet() {
    let (stores, source) = stores(4);
    let links: Vec<(usize, usize)> = (0..4)
        .flat_map(|n| [(n, (n + 1) % 4), ((n + 1) % 4, n)])
        .collect();
    let mut ring = Net::new(stores, &links);
    ring.settle();
    upper(&ring.stores[0].db, &source);
    // An edit at the far side meets the resend on its way.
    ring.stores[2].write("UPDATE items SET body = 'edited'");

    ring.settle();

    assert_eq!(ring.titles(), vec![Some("OLD".to_string()); 4]);
    assert_eq!(ring.round(), 0);
}

#[test]
fn a_resend_that_changes_nothing_is_not_passed_on() {
    let (stores, source) = stores(2);
    stores[1].write("UPDATE items SET title = 'edited'");
    let before = own_changes(&stores[1].db, None).len();
    upper(&stores[0].db, &source);

    let resent = own_changes(&stores[0].db, None);
    stores[1].db.apply_remote_changes(resent).unwrap();

    assert_eq!(own_changes(&stores[1].db, None).len(), before);
}

#[test]
fn a_delete_resent_after_a_table_rename_is_passed_on() {
    const RENAME: &str = "ALTER TABLE items RENAME TO things";
    let (stores, _) = stores(3);
    // The delete reached no one before the rename, and all are past it.
    stores[0].write("DELETE FROM items");
    let past = own_changes(&stores[0].db, None);
    let past = crate::hlc_max(past.iter().map(ColumnChange::delivery_hlc))
        .unwrap()
        .to_string();
    for store in &stores {
        store.write(RENAME);
    }
    let mut line = Net::new(stores, &[(0, 1), (1, 2)]);
    line.links[0].2 = Some(past);
    line.links[1].2 = crate::hlc_max(
        own_changes(&line.stores[1].db, None)
            .iter()
            .map(ColumnChange::delivery_hlc),
    )
    .map(str::to_string);

    line.settle();

    for store in &line.stores {
        assert_eq!(store.count("SELECT COUNT(*) FROM things"), 0);
    }
    let log = line.stores[2]
        .db
        .scan_table_for_local_changes(DELETED_ROWS_TABLE, None, ScanFilters::default())
        .unwrap();
    assert!(log.iter().all(verifies));
}

#[test]
fn one_delivery_is_passed_on_as_one() {
    let (stores, source) = stores(2);
    source.add("0002_both", "UPDATE items SET title = 'one', body = 'two';");
    stores[0].db.apply_migrations().unwrap();
    let resent = own_changes(&stores[0].db, None);
    stores[1].db.apply_remote_changes(resent).unwrap();

    let passed_on = own_changes(&stores[1].db, None);
    assert_eq!(passed_on.len(), 2);
    assert_eq!(passed_on[0].delivered_at, passed_on[1].delivered_at);
    assert!(passed_on[0].delivered_at.is_some());
}

#[test]
fn a_forwarded_row_is_queued_under_the_key_the_store_ships() {
    const MEMBERS: (&str, &str) = (
        "0001_members",
        "CREATE TABLE members (user_id TEXT NOT NULL, group_id TEXT NOT NULL, role TEXT, \
         PRIMARY KEY (user_id, group_id));",
    );
    const ROLE: (&str, &str) = ("0002_role", "UPDATE members SET role = upper(role);");
    let source = GrowingSource::with(&[MEMBERS]);
    let (a, b) = (
        store(source.clone()),
        store(GrowingSource::with(&[MEMBERS])),
    );
    let members = |store: &Store| {
        store
            .db
            .scan_table_for_local_changes("members", None, ScanFilters::default())
            .unwrap()
    };
    a.write("INSERT INTO members (user_id, group_id, role) VALUES ('u', 'g', 'r')");
    b.db.apply_remote_changes(members(&a)).unwrap();
    source.add(ROLE.0, ROLE.1);
    a.db.apply_migrations().unwrap();
    b.db.apply_remote_changes(members(&a)).unwrap();

    let key = r#"{"user_id":"u","group_id":"g"}"#;
    let queued = "SELECT row_pks FROM haex_crdt_resend_no_sync";
    assert_eq!(b.text(queued).as_deref(), Some(key));
    b.write("DELETE FROM members");
    assert_eq!(b.count("SELECT COUNT(*) FROM haex_crdt_resend_no_sync"), 0);
}
