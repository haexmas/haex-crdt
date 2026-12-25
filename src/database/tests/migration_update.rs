//! An `UPDATE` in a consumer migration (spec 014, US2): its result follows
//! the value it was computed from directly, so every later edit wins
//! wherever and whenever the migration runs, and peers past the old value
//! get the new one.

use std::sync::Arc;

use super::super::*;
use super::held_support::{store, GrowingSource, Store};
use super::renamed_columns::hlcs;
use super::resend_support::{own_changes, verifies};
use crate::crdt::hlc_order::just_above;
use crate::table_names::TABLE_CRDT_CONFIGS;
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const UPPER: (&str, &str) = ("0002_upper", "UPDATE items SET title = upper(title);");

/// A store that migrates when it opens again or with `apply_migrations`.
struct Migrating {
    source: Arc<GrowingSource>,
    store: Store,
    on_open: bool,
}

impl Migrating {
    fn new(on_open: bool) -> Self {
        let source = GrowingSource::with(&[ITEMS]);
        Migrating {
            store: store(source.clone()),
            source,
            on_open,
        }
    }

    fn migrate(mut self, (name, sql): (&str, &str)) -> Self {
        self.source.add(name, sql);
        if self.on_open {
            let Store { db, fx } = self.store;
            drop(db);
            let db = Database::open(fx.config.clone()).unwrap();
            self.store = Store { db, fx };
        } else {
            self.store.db.apply_migrations().unwrap();
        }
        self
    }

    fn title(&self) -> Option<String> {
        self.store.text("SELECT title FROM items WHERE id = 'a'")
    }

    fn all(&self) -> Vec<ColumnChange> {
        own_and_received(&self.store.db)
    }

    fn take(&self, changes: Vec<ColumnChange>) -> usize {
        let outcome = self.store.db.apply_remote_changes(changes).unwrap();
        outcome.report.applied
    }
}

fn own_and_received(db: &Database) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap()
}

/// Two stores that hold the same row `a`.
fn pair(on_open: bool) -> (Migrating, Migrating) {
    let (a, b) = (Migrating::new(on_open), Migrating::new(on_open));
    a.store
        .write("INSERT INTO items (id, title, body) VALUES ('a', 'old', 'b')");
    b.take(a.all());
    (a, b)
}

#[test]
fn the_result_follows_its_previous_value_and_nothing_else_moves() {
    for on_open in [true, false] {
        let (a, _) = pair(on_open);
        a.store.write("UPDATE items SET body = 'newer'");
        let before = hlcs(&a.store.db, "items", "a");
        let a = a.migrate(UPPER);

        let after = hlcs(&a.store.db, "items", "a");
        let previous = before["title"].as_str().unwrap();
        assert_eq!(after["title"], just_above(previous).unwrap(), "{on_open}");
        assert_eq!(after["body"], before["body"], "{on_open}");
        let changes = a.all();
        assert!(changes.iter().all(verifies), "{on_open}");
        let resent: Vec<_> = changes
            .iter()
            .filter(|c| c.delivered_at.is_some())
            .collect();
        assert_eq!(resent.len(), 1, "{on_open}: the changed value only");
        assert_eq!(resent[0].column_name, "title");
        assert!(
            crate::crdt::hlc::hlc_is_newer(
                resent[0].delivery_hlc(),
                before["body"].as_str().unwrap()
            ),
            "{on_open}: under a new delivery stamp"
        );
        let row_hlc = a.store.text("SELECT haex_hlc_no_sync FROM items").unwrap();
        assert_eq!(row_hlc, before["body"].as_str().unwrap(), "{on_open}");
    }
}

#[test]
fn a_peer_past_the_old_value_receives_the_new_one() {
    for on_open in [true, false] {
        let (a, b) = pair(on_open);
        let sent = own_changes(&a.store.db, None);
        let cursor = crate::hlc_max(sent.iter().map(ColumnChange::delivery_hlc))
            .unwrap()
            .to_string();
        let a = a.migrate(UPPER);
        assert_eq!(b.take(own_changes(&a.store.db, Some(&cursor))), 1);
        assert_eq!(b.title().as_deref(), Some("OLD"), "{on_open}");
    }
}

#[test]
fn an_edit_wins_over_the_migration_in_every_order() {
    for on_open in [true, false] {
        for b_migrates in [true, false] {
            for a_first in [true, false] {
                let (a, b) = pair(on_open);
                // Neither the row's clock nor the time of the migration count.
                b.store.write("UPDATE items SET title = 'EDIT'");
                a.store.write("UPDATE items SET body = 'newer'");
                let a = a.migrate(UPPER);
                let b = if b_migrates { b.migrate(UPPER) } else { b };
                if a_first {
                    b.take(a.all());
                    a.take(b.all());
                } else {
                    a.take(b.all());
                    b.take(a.all());
                }
                let at = format!("open {on_open}, b migrates {b_migrates}, a first {a_first}");
                assert_eq!(a.title().as_deref(), Some("EDIT"), "{at}");
                assert_eq!(b.title().as_deref(), Some("EDIT"), "{at}");
                assert_eq!(a.take(b.all()) + b.take(a.all()), 0, "{at}: settled");
            }
        }
    }
}

#[test]
fn an_edit_after_the_migration_wins() {
    let (a, b) = pair(true);
    let (a, b) = (a.migrate(UPPER), b.migrate(UPPER));
    b.store.write("UPDATE items SET title = 'later'");
    a.take(b.all());
    b.take(a.all());
    assert_eq!(a.title().as_deref(), Some("later"));
    assert_eq!(b.title().as_deref(), Some("later"));
}

#[test]
fn stores_that_ran_the_same_migration_have_nothing_to_exchange() {
    let (a, b) = pair(true);
    let (a, b) = (a.migrate(UPPER), b.migrate(UPPER));
    assert_eq!(a.take(b.all()), 0);
    assert_eq!(b.take(a.all()), 0);
    assert_eq!(
        hlcs(&a.store.db, "items", "a"),
        hlcs(&b.store.db, "items", "a")
    );
}

#[test]
fn a_value_the_migration_leaves_equal_keeps_its_clock() {
    let (a, _) = pair(true);
    let before = hlcs(&a.store.db, "items", "a");
    let a = a.migrate(("0002_same", "UPDATE items SET title = title;"));
    assert_eq!(hlcs(&a.store.db, "items", "a"), before);
    assert!(a.all().iter().all(|c| c.delivered_at.is_none()));
}

#[test]
fn a_column_the_migration_adds_and_fills_keeps_the_baseline() {
    let (a, _) = pair(true);
    let a = a.migrate((
        "0002_state",
        "ALTER TABLE items ADD COLUMN state TEXT;\n--> statement-breakpoint\n\
         UPDATE items SET state = title;",
    ));
    assert_eq!(hlcs(&a.store.db, "items", "a")["state"], "0/1");
    assert!(a.all().iter().all(verifies));
}

#[test]
fn a_second_update_in_the_migration_follows_the_first() {
    let (a, _) = pair(false);
    let before = hlcs(&a.store.db, "items", "a");
    let a = a.migrate((
        "0002_twice",
        "UPDATE items SET title = 'one';\n--> statement-breakpoint\n\
         UPDATE items SET title = 'two';",
    ));
    let once = just_above(before["title"].as_str().unwrap()).unwrap();
    let twice = just_above(&once).unwrap();
    assert_eq!(hlcs(&a.store.db, "items", "a")["title"], twice);
    let row_hlc = a.store.text("SELECT haex_hlc_no_sync FROM items");
    assert_eq!(row_hlc, Some(twice), "the row covers its newest column");
    let changes = a.all();
    assert_eq!(
        changes.iter().filter(|c| c.delivered_at.is_some()).count(),
        1
    );
    assert!(changes.iter().all(verifies));
}

#[test]
fn a_write_after_the_migration_is_stamped_as_usual() {
    let (a, _) = pair(false);
    let a = a.migrate(UPPER);
    let migrated = hlcs(&a.store.db, "items", "a")["title"].clone();
    let resent = |store: &Store| store.count("SELECT COUNT(*) FROM haex_crdt_resend_no_sync");
    let queued = resent(&a.store);
    a.store.write("UPDATE items SET title = 'later'");
    let written = hlcs(&a.store.db, "items", "a")["title"].clone();
    assert_ne!(written, just_above(migrated.as_str().unwrap()).unwrap());
    assert_eq!(resent(&a.store), queued);
    let marks =
        format!("SELECT COUNT(*) FROM {TABLE_CRDT_CONFIGS} WHERE key = 'consumer_migration'");
    assert_eq!(a.store.count(&marks), 0, "the mark ends with the migration");
}

#[test]
fn the_ordinary_triggers_are_back_even_when_the_next_migration_fails() {
    let triggers = |db: &Database| -> Vec<String> {
        db.with_locked_conn(|conn| {
            let sql = "SELECT sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name";
            let mut statement = conn.prepare(sql)?;
            let rows = statement.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
    };
    let (a, _) = pair(false);
    let before = triggers(&a.store.db);
    a.source.add(UPPER.0, UPPER.1);
    a.source
        .add("0003_fails", "UPDATE missing SET title = 'x';");
    assert!(a.store.db.apply_migrations().is_err());
    assert_eq!(a.title().as_deref(), Some("OLD"), "the first one stays");
    assert_eq!(triggers(&a.store.db), before);
}

#[test]
fn an_update_after_a_rollback_to_a_savepoint_is_still_a_migration() {
    let (a, _) = pair(true);
    let before = hlcs(&a.store.db, "items", "a");
    let a = a.migrate((
        "0002_savepoint",
        "SAVEPOINT s;\n--> statement-breakpoint\n\
         UPDATE items SET title = 'gone';\n--> statement-breakpoint\n\
         ROLLBACK TO s;\n--> statement-breakpoint\n\
         UPDATE items SET title = upper(title);",
    ));
    let previous = before["title"].as_str().unwrap();
    assert_eq!(
        hlcs(&a.store.db, "items", "a")["title"],
        just_above(previous).unwrap()
    );
}
