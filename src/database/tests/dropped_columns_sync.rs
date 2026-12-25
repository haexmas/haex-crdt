//! A dropped column between stores (spec 014, US1): whichever route dropped
//! it, a peer that still has it cannot hold or delay anything here, and the
//! column can be added again under its name as often as wanted.

use std::sync::Arc;

use serde_json::json;

use super::super::*;
use super::held_support::{assert_accounted, flat, store, store_with, GrowingSource, Store};
use super::renamed_columns::{hlcs, schema};
use super::signed_apply::signed_by;
use crate::crdt::dropped;
use crate::signature::TestSigner;
use crate::{ColumnChange, HeldReason, RefusalReason, SkipReason};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, extra TEXT);",
);

/// How a store changes its schema.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Route {
    MigrationOnOpen,
    MigrationApplied,
    SchemaWrite,
    PlainWrite,
}

const ROUTES: [Route; 4] = [
    Route::MigrationOnOpen,
    Route::MigrationApplied,
    Route::SchemaWrite,
    Route::PlainWrite,
];

/// A store whose schema changes take one route.
struct Changing {
    route: Route,
    source: Arc<GrowingSource>,
    store: Option<Store>,
    changes: usize,
}

impl Changing {
    fn new(route: Route) -> Self {
        let source = GrowingSource::with(&[ITEMS]);
        Changing {
            route,
            store: Some(store(source.clone())),
            source,
            changes: 1,
        }
    }

    fn get(&self) -> &Store {
        self.store.as_ref().unwrap()
    }

    fn change(&mut self, statements: &[&str]) {
        self.changes += 1;
        let name = format!("{:04}_change", self.changes);
        let migration = statements.join(";\n--> statement-breakpoint\n");
        match self.route {
            Route::MigrationOnOpen => {
                self.source.add(&name, &migration);
                let Store { db, fx } = self.store.take().unwrap();
                drop(db);
                let db = Database::open(fx.config.clone()).unwrap();
                self.store = Some(Store { db, fx });
            }
            Route::MigrationApplied => {
                self.source.add(&name, &migration);
                self.get().db.apply_migrations().unwrap();
            }
            Route::SchemaWrite => schema(&self.get().db, statements).unwrap(),
            Route::PlainWrite => self
                .get()
                .db
                .write(|tx| {
                    statements
                        .iter()
                        .try_for_each(|s| tx.execute(s, &[]).map(|_| ()))
                })
                .unwrap(),
        }
    }

    fn extra(&self) -> Option<String> {
        self.get().text("SELECT extra FROM items WHERE id = 'a'")
    }
}

fn listed(store: &Store) -> Vec<(String, String)> {
    store
        .db
        .with_locked_conn(|conn| Ok(dropped::read(conn)?.unwrap()))
        .unwrap()
        .into_iter()
        .collect()
}

fn pair(table: &str, column: &str) -> (String, String) {
    (table.into(), column.into())
}

fn all(store: &Store) -> Vec<ColumnChange> {
    flat(&store.groups(&["items"]))
}

const DROP: &str = "ALTER TABLE items DROP COLUMN extra";
const ADD: &str = "ALTER TABLE items ADD COLUMN extra TEXT";

#[test]
fn a_late_value_for_a_dropped_column_is_discarded_and_holds_nothing() {
    for route in ROUTES {
        let b = store(GrowingSource::with(&[ITEMS]));
        b.write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
        let mut a = Changing::new(route);
        a.change(&[DROP]);

        let changes = all(&b);
        let outcome = a.get().db.apply_remote_changes(changes.clone()).unwrap();

        assert_accounted(&outcome, changes.len(), 0);
        assert_eq!(outcome.report.applied, 1, "{route:?}: the other column");
        assert_eq!(outcome.report.skipped_dropped_column, 1, "{route:?}");
        assert_eq!(outcome.skipped[0].reason, SkipReason::DroppedColumn);
        assert!(a.get().held().is_empty(), "{route:?}");
        let newest = crate::hlc_max(changes.iter().map(|c| c.hlc_timestamp.as_str()));
        assert_eq!(
            a.get()
                .db
                .progress()
                .unwrap()
                .values()
                .next()
                .map(String::as_str),
            newest,
            "{route:?}: the value counts as received"
        );
    }
}

#[test]
fn a_column_is_dropped_and_added_again_three_times_on_every_route() {
    for route in ROUTES {
        let b = store(GrowingSource::with(&[ITEMS]));
        b.write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
        let mut a = Changing::new(route);
        a.get().db.apply_remote_changes(all(&b)).unwrap();
        for round in 0..3 {
            a.change(&[DROP]);
            assert_eq!(listed(a.get()), [pair("items", "extra")], "{route:?}");
            b.write(&format!("UPDATE items SET extra = 'late {round}'"));
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            assert!(a.get().held().is_empty(), "{route:?} {round}");

            a.change(&[ADD]);
            assert!(listed(a.get()).is_empty(), "{route:?}: the drop is over");
            assert_eq!(a.extra(), None);
            // The empty column does not win over the value peers have.
            b.db.apply_remote_changes(all(a.get())).unwrap();
            let late = Some(format!("late {round}"));
            assert_eq!(b.text("SELECT extra FROM items"), late, "{route:?}");
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            assert_eq!(a.extra(), late, "{route:?} {round}");

            a.get()
                .write(&format!("UPDATE items SET extra = 'new {round}'"));
            b.db.apply_remote_changes(all(a.get())).unwrap();
            let new = Some(format!("new {round}"));
            assert_eq!(b.text("SELECT extra FROM items"), new, "{route:?}");
        }
    }
}

const REBUILD: [&str; 4] = [
    "CREATE TABLE __new_items (id TEXT PRIMARY KEY NOT NULL, body TEXT)",
    "INSERT INTO __new_items (id, body, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync) SELECT id, body, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync FROM items",
    "DROP TABLE items",
    "ALTER TABLE __new_items RENAME TO items",
];
const REBUILD_AWAY: [&str; 4] = [
    "ALTER TABLE items RENAME TO __old_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT)",
    "INSERT INTO items (id, body, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync) SELECT id, body, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync FROM __old_items",
    "DROP TABLE __old_items",
];

#[test]
fn a_rebuild_without_the_column_drops_it_and_it_can_come_back() {
    for route in [Route::MigrationOnOpen, Route::MigrationApplied] {
        for rebuild in [REBUILD, REBUILD_AWAY] {
            let b = store(GrowingSource::with(&[ITEMS]));
            b.write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
            let mut a = Changing::new(route);
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            for round in 0..3 {
                a.change(&rebuild);
                assert_eq!(listed(a.get()), [pair("items", "extra")], "{route:?}");
                let changes = all(&b);
                let outcome = a.get().db.apply_remote_changes(changes).unwrap();
                assert_eq!(outcome.report.held, 0, "{route:?}");

                a.change(&[ADD]);
                assert!(listed(a.get()).is_empty(), "{route:?}");
                a.get().db.apply_remote_changes(all(&b)).unwrap();
                assert_eq!(a.extra().as_deref(), Some("x"), "{route:?} {round}");
            }
        }
    }
}

#[test]
fn a_rebuild_without_the_column_leaves_no_records_of_it() {
    let mut a = Changing::new(Route::MigrationOnOpen);
    a.get()
        .write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
    let queued = "SELECT COUNT(*) FROM haex_crdt_resend_no_sync WHERE column_name = 'extra'";
    a.change(&["UPDATE items SET extra = 'y'"]);
    assert_eq!(a.get().count(queued), 1);

    a.change(&REBUILD);
    assert!(hlcs(&a.get().db, "items", "a").get("extra").is_none());
    assert_eq!(a.get().count(queued), 0);
}

#[test]
fn a_verbatim_rebuild_in_a_schema_write_drops_the_column_too() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(all(&b)).unwrap();
    for _ in 0..3 {
        rebuild_verbatim(&a.db);
        assert_eq!(listed(&a), [pair("items", "extra")]);
        let outcome = a.db.apply_remote_changes(all(&b)).unwrap();
        assert_eq!(outcome.report.skipped_dropped_column, 1);

        schema(&a.db, &[ADD]).unwrap();
        a.db.apply_remote_changes(all(&b)).unwrap();
        assert_eq!(a.text("SELECT extra FROM items"), Some("x".into()));
    }
}

fn rebuild_verbatim(db: &Database) {
    let guard = SqlGuard {
        authorizer: Arc::new(|_| crate::Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    };
    let options = GuardedWriteOptions {
        schema_mode: true,
        local: false,
    };
    db.write_guarded_with(&guard, options, |tx| {
        tx.execute(REBUILD[0], &[])?;
        tx.copy_rows_verbatim(
            "INSERT INTO __new_items (id, body) SELECT id, body FROM items",
            &[],
        )?;
        tx.execute(REBUILD[2], &[])?;
        tx.execute(REBUILD[3], &[])?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_drop_takes_the_held_values_of_the_column_and_leaves_the_rest() {
    const NOTE: &str = "ALTER TABLE items ADD COLUMN note TEXT";
    let b = store(GrowingSource::with(&[ITEMS, ("0002_note", NOTE)]));
    b.write("INSERT INTO items (id, body, extra, note) VALUES ('a', 'b', 'x', 'n')");
    for route in ROUTES {
        let mut a = Changing::new(route);
        a.get().db.apply_remote_changes(all(&b)).unwrap();
        assert_eq!(a.get().held().len(), 1);

        a.change(&[DROP]);
        assert_eq!(
            a.get().held()[0].reason,
            HeldReason::MissingColumn {
                table: "items".into(),
                column: "note".into()
            },
            "{route:?}: the rest still waits"
        );
        a.change(&[NOTE, ADD]);
        assert!(a.get().held().is_empty(), "{route:?}");
        assert_eq!(
            a.get().text("SELECT body || note FROM items"),
            Some("bn".into())
        );
        assert_eq!(
            a.extra(),
            None,
            "{route:?}: its held value went with the drop"
        );
    }
}

#[test]
fn a_held_group_of_the_dropped_column_only_is_removed() {
    let signer = TestSigner::new("vault");
    let a = store_with(GrowingSource::with(&[ITEMS]), |config| {
        config.signature_provider = Arc::new(signer.clone());
    });
    a.write("INSERT INTO items (id, body) VALUES ('a', 'b')");
    let mut change = all(&a)
        .into_iter()
        .find(|c| c.column_name == "extra")
        .unwrap();
    change.value = json!("strange");
    a.db.apply_remote_changes(vec![signed_by("stranger", change)])
        .unwrap();
    assert_eq!(a.held().len(), 1);

    a.write(DROP);

    assert!(a.held().is_empty());
}

#[test]
fn a_dropped_column_is_told_from_one_that_never_existed_or_was_renamed() {
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source);
    a.write("ALTER TABLE items RENAME COLUMN extra TO label");
    assert!(
        listed(&a).is_empty(),
        "a renamed column still has its values"
    );
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, extra) VALUES ('a', 'x')");
    a.db.apply_remote_changes(all(&b)).unwrap();
    assert_eq!(a.held().len(), 1, "held as before");

    a.write("ALTER TABLE items RENAME COLUMN label TO label_no_sync");
    assert_eq!(listed(&a), [pair("items", "label")], "it left sync");
    a.write("ALTER TABLE items RENAME COLUMN body TO label");
    assert!(listed(&a).is_empty(), "a rename brings the name back");
}

#[test]
fn the_list_follows_a_table_rename_and_ends_with_the_table() {
    for route in ROUTES {
        let mut a = Changing::new(route);
        a.change(&[DROP]);
        a.change(&["ALTER TABLE items RENAME TO things"]);
        assert_eq!(listed(a.get()), [pair("things", "extra")], "{route:?}");
        a.change(&[
            "ALTER TABLE things RENAME TO goods",
            "ALTER TABLE goods DROP COLUMN body",
            "ALTER TABLE goods ADD COLUMN size TEXT",
        ]);
        assert_eq!(
            listed(a.get()),
            [pair("goods", "body"), pair("goods", "extra")],
            "{route:?}"
        );
        a.change(&["DROP TABLE goods"]);
        assert!(listed(a.get()).is_empty(), "{route:?}");
    }
}

#[test]
fn a_column_replaced_in_one_change_starts_without_the_old_records() {
    for route in ROUTES {
        let mut a = Changing::new(route);
        a.get()
            .write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
        a.change(&[DROP, "ALTER TABLE items ADD COLUMN extra TEXT DEFAULT 'n'"]);
        assert!(listed(a.get()).is_empty(), "{route:?}");
        let extra = all(a.get())
            .into_iter()
            .find(|c| c.column_name == "extra")
            .unwrap();
        assert_eq!(extra.hlc_timestamp, "0/1", "{route:?}");
        assert_eq!(extra.value, json!("n"));
    }
}

#[test]
fn a_rebuild_and_a_new_column_of_the_name_in_one_migration_start_afresh() {
    let mut a = Changing::new(Route::MigrationApplied);
    a.get()
        .write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
    a.change(
        &[
            &REBUILD[..],
            &["ALTER TABLE items ADD COLUMN extra TEXT DEFAULT 'n'"],
        ]
        .concat(),
    );
    let extra = all(a.get())
        .into_iter()
        .find(|c| c.column_name == "extra")
        .unwrap();
    assert_eq!(extra.hlc_timestamp, "0/1");
}

#[test]
fn a_drop_that_is_undone_leaves_no_trace() {
    let a = store(GrowingSource::with(&[ITEMS]));
    let failed = a.db.write(|tx| {
        tx.execute(DROP, &[])?;
        tx.execute("SELECT no_such_column FROM items", &[])
    });
    assert!(failed.is_err());
    assert!(listed(&a).is_empty());
}

#[test]
fn a_value_for_a_dropped_column_is_verified_before_it_is_discarded() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write(DROP);
    let mut changes = all(&b);
    for change in &mut changes {
        if change.column_name == "extra" {
            change.value = json!("forged");
        }
    }
    let outcome = a.db.apply_remote_changes(changes).unwrap();
    assert!(matches!(
        outcome.groups.refused[0].reason,
        RefusalReason::Signature { .. }
    ));
}

#[test]
fn a_column_replaced_in_one_change_does_not_get_the_held_value_of_the_old_one() {
    const NOTE: &str = "ALTER TABLE items ADD COLUMN note TEXT";
    let b = store(GrowingSource::with(&[ITEMS, ("0002_note", NOTE)]));
    b.write("INSERT INTO items (id, body, extra, note) VALUES ('a', 'b', 'x', 'n')");
    for route in ROUTES {
        for rebuilt in [false, true] {
            if rebuilt && matches!(route, Route::SchemaWrite | Route::PlainWrite) {
                continue;
            }
            let drop = if rebuilt { &REBUILD[..] } else { &[DROP] };
            let mut a = Changing::new(route);
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            assert_eq!(a.get().held().len(), 1);
            a.change(&[drop, &[ADD, NOTE]].concat());
            assert!(a.get().held().is_empty(), "{route:?}");
            assert_eq!(a.get().text("SELECT note FROM items"), Some("n".into()));
            assert_eq!(a.extra(), None, "{route:?} {rebuilt}");
        }
    }
}

struct ScopePerTable;

impl HoldPolicy for ScopePerTable {
    fn scope(&self, table_name: &str) -> Option<String> {
        Some(table_name.to_string())
    }
}

#[test]
fn a_held_group_moves_to_the_scope_of_what_a_drop_left_of_it() {
    const LATER: (&str, &str) = ("0002_later", "ALTER TABLE later ADD COLUMN note TEXT");
    const TABLES: (&str, &str) = (
        "0001_tables",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, extra TEXT);\n\
         --> statement-breakpoint\n\
         CREATE TABLE later (id TEXT PRIMARY KEY NOT NULL);",
    );
    let b = store(GrowingSource::with(&[TABLES, LATER]));
    b.db.write(|tx| {
        tx.execute("INSERT INTO items (id, extra) VALUES ('a', 'x')", &[])?;
        tx.execute("INSERT INTO later (id, note) VALUES ('a', 'n')", &[])
    })
    .unwrap();
    let a = store_with(GrowingSource::with(&[TABLES]), |config| {
        config.hold_policy = Arc::new(ScopePerTable);
    });
    a.db.apply_remote_changes(flat(&b.groups(&["items", "later"])))
        .unwrap();
    assert_eq!(a.held()[0].scope.as_deref(), Some("items"));
    a.write(DROP);
    assert_eq!(a.held()[0].scope.as_deref(), Some("later"));
}
