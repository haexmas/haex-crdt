//! Deletes recorded before their table was renamed (spec 014, US3): they
//! name the new table, so a peer that ran the same rename still drops the
//! row, whether or not it had pulled past the delete.

use super::super::*;
use super::held_support::{store, GrowingSource, Store};
use super::resend_support::{own_changes, verifies};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);\n--> statement-breakpoint\n\
     CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const RENAME: (&str, &str) = ("0002_things", "ALTER TABLE items RENAME TO things;");
const SWAP: (&str, &str) = (
    "0002_swap",
    "ALTER TABLE items RENAME TO tmp;\n--> statement-breakpoint\n\
     ALTER TABLE notes RENAME TO items;\n--> statement-breakpoint\n\
     ALTER TABLE tmp RENAME TO notes;",
);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Route {
    Open,
    Apply,
    Write,
}
const ROUTES: [Route; 3] = [Route::Open, Route::Apply, Route::Write];

struct Peer {
    source: std::sync::Arc<GrowingSource>,
    store: Store,
}

impl Peer {
    fn new() -> Self {
        let source = GrowingSource::with(&[ITEMS]);
        Peer {
            store: store(source.clone()),
            source,
        }
    }

    fn migrate(mut self, route: Route, (name, sql): (&str, &str)) -> Self {
        match route {
            Route::Open => {
                self.source.add(name, sql);
                let Store { db, fx } = self.store;
                drop(db);
                let db = Database::open(fx.config.clone()).unwrap();
                self.store = Store { db, fx };
            }
            Route::Apply => {
                self.source.add(name, sql);
                self.store.db.apply_migrations().unwrap();
            }
            Route::Write => self
                .store
                .db
                .write(|tx| {
                    sql.split("--> statement-breakpoint")
                        .try_for_each(|s| tx.execute(s, &[]).map(|_| ()))
                })
                .unwrap(),
        }
        self
    }

    fn take(&self, changes: Vec<ColumnChange>) {
        self.store.db.apply_remote_changes(changes).unwrap();
    }

    fn rows(&self, table: &str) -> i64 {
        self.store.count(&format!("SELECT COUNT(*) FROM {table}"))
    }

    fn log(&self) -> Vec<ColumnChange> {
        self.store
            .db
            .scan_table_for_local_changes(DELETED_ROWS_TABLE, None, ScanFilters::default())
            .unwrap()
    }

    fn cursor(&self) -> String {
        let changes = own_changes(&self.store.db, None);
        crate::hlc_max(changes.iter().map(ColumnChange::delivery_hlc))
            .unwrap()
            .to_string()
    }
}

/// Two stores holding row `a` in `items` and in `notes`.
fn pair() -> (Peer, Peer) {
    let (a, b) = (Peer::new(), Peer::new());
    a.store
        .write("INSERT INTO items (id, title) VALUES ('a', 't')");
    a.store
        .write("INSERT INTO notes (id, title) VALUES ('a', 'n')");
    b.take(own_changes(&a.store.db, None));
    (a, b)
}

#[test]
fn a_delete_no_peer_has_pulled_survives_the_rename() {
    for route in ROUTES {
        let (a, b) = pair();
        a.store.write("DELETE FROM items");
        let a = a.migrate(route, RENAME);
        let b = b.migrate(route, RENAME);
        assert!(a.log().iter().all(verifies), "{route:?}");

        a.take(own_changes(&b.store.db, None));
        b.take(own_changes(&a.store.db, None));

        assert_eq!((a.rows("things"), b.rows("things")), (0, 0), "{route:?}");
        assert_eq!(b.rows("notes"), 1);
    }
}

#[test]
fn a_peer_past_the_delete_gets_it_again_under_the_new_name() {
    for route in ROUTES {
        let (a, b) = pair();
        a.store.write("DELETE FROM items");
        let cursor = a.cursor();
        let a = a.migrate(route, RENAME);
        let b = b.migrate(route, RENAME);
        b.take(own_changes(&a.store.db, Some(&cursor)));
        assert_eq!(b.rows("things"), 0, "{route:?}");
    }
}

#[test]
fn a_peer_that_renames_later_drops_the_row_then() {
    let (a, b) = pair();
    a.store.write("DELETE FROM items");
    let a = a.migrate(Route::Open, RENAME);
    b.take(own_changes(&a.store.db, None));
    assert_eq!(b.rows("items"), 1, "waits for the table");
    let b = b.migrate(Route::Apply, RENAME);
    assert!(b.store.held().is_empty());
    assert_eq!(b.rows("things"), 0);
}

#[test]
fn a_peer_that_already_applied_the_delete_keeps_it_through_the_rename() {
    for route in ROUTES {
        let (a, b) = pair();
        // An old copy of the row, offered again after the rename.
        let c = Peer::new();
        c.take(own_changes(&a.store.db, None));
        a.store.write("DELETE FROM items");
        b.take(own_changes(&a.store.db, None));
        let b = b.migrate(route, RENAME);
        let c = c.migrate(route, RENAME);
        b.take(
            c.store
                .db
                .scan_table_for_local_changes("things", None, ScanFilters::default())
                .unwrap(),
        );
        assert_eq!(b.rows("things"), 0, "{route:?}");
    }
}

#[test]
fn swapped_names_keep_each_tables_deletes() {
    for route in ROUTES {
        let (a, b) = pair();
        a.store.write("DELETE FROM items");
        let a = a.migrate(route, SWAP);
        let b = b.migrate(route, SWAP);
        b.take(own_changes(&a.store.db, None));
        // What was `items` is `notes` now.
        assert_eq!((b.rows("notes"), b.rows("items")), (0, 1), "{route:?}");
        assert_eq!(b.store.text("SELECT title FROM items"), Some("n".into()));
        assert!(a.log().iter().all(verifies), "{route:?}");
    }
}

#[test]
fn a_delete_in_the_migration_after_the_rename_names_the_new_table() {
    for route in [Route::Open, Route::Apply] {
        let (a, b) = pair();
        let a = a.migrate(
            route,
            (
                "0002_things",
                "ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
                 DELETE FROM things;",
            ),
        );
        let b = b.migrate(route, RENAME);
        b.take(own_changes(&a.store.db, None));
        assert_eq!(b.rows("things"), 0, "{route:?}");
    }
}

#[test]
fn a_row_inserted_again_after_the_rename_retires_its_delete() {
    let (a, b) = pair();
    a.store.write("DELETE FROM items");
    let a = a.migrate(Route::Apply, RENAME);
    a.store
        .write("INSERT INTO things (id, title) VALUES ('a', 'again')");
    let b = b.migrate(Route::Apply, RENAME);
    b.take(own_changes(&a.store.db, None));
    assert_eq!(
        b.store.text("SELECT title FROM things"),
        Some("again".into())
    );
}

const COPY: &str = "(id, title, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync) SELECT id, title, haex_hlc_no_sync, haex_column_hlcs_no_sync, \
     haex_column_sigs_no_sync FROM";

#[test]
fn a_rebuild_under_the_same_name_leaves_the_deletes_alone() {
    let rebuilds = [
        format!(
            "CREATE TABLE __new (id TEXT PRIMARY KEY NOT NULL, title TEXT);\
             \n--> statement-breakpoint\nINSERT INTO __new {COPY} items;\
             \n--> statement-breakpoint\nDROP TABLE items;\
             \n--> statement-breakpoint\nALTER TABLE __new RENAME TO items;"
        ),
        format!(
            "ALTER TABLE items RENAME TO __old;\
             \n--> statement-breakpoint\n\
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);\
             \n--> statement-breakpoint\nINSERT INTO items {COPY} __old;\
             \n--> statement-breakpoint\nDROP TABLE __old;"
        ),
    ];
    for rebuild in &rebuilds {
        for route in [Route::Open, Route::Apply] {
            let (a, b) = pair();
            a.store.write("DELETE FROM items");
            let before: Vec<_> = a.log();
            let a = a.migrate(route, ("0002_rebuild", rebuild));
            // The rebuild's `DROP TABLE` deletes no row of the store.
            assert_eq!(a.log(), before, "{route:?} {rebuild}");
            b.take(own_changes(&a.store.db, None));
            assert_eq!(b.rows("items"), 0, "{route:?}");
        }
    }
}

#[test]
fn deletes_and_dropped_columns_follow_a_rebuilt_table_that_is_renamed() {
    for route in [Route::Open, Route::Apply] {
        let (a, b) = pair();
        a.store.write("DELETE FROM items");
        a.store.write("ALTER TABLE items ADD COLUMN extra TEXT");
        a.store.write("ALTER TABLE items DROP COLUMN extra");
        let rebuild = format!(
            "ALTER TABLE items RENAME TO __old;\n--> statement-breakpoint\n\
             CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);\n\
             --> statement-breakpoint\n\
             INSERT INTO items {COPY} __old;\n--> statement-breakpoint\n\
             DROP TABLE __old;\n--> statement-breakpoint\n\
             ALTER TABLE items RENAME TO things;"
        );
        let a = a.migrate(route, ("0002_things", &rebuild));
        let b = b.migrate(route, RENAME);
        let dropped =
            "SELECT table_name || '.' || column_name FROM haex_crdt_dropped_columns_no_sync";
        assert_eq!(a.store.text(dropped).as_deref(), Some("things.extra"));
        assert!(a.log().iter().all(verifies), "{route:?}");
        b.take(own_changes(&a.store.db, None));
        assert_eq!(b.rows("things"), 0, "{route:?}");
    }
}

#[test]
fn a_rename_beside_a_passing_unique_index_is_accepted() {
    for route in [Route::Open, Route::Apply] {
        let (a, _) = pair();
        let a = a.migrate(
            route,
            (
                "0002_things",
                "CREATE UNIQUE INDEX passing ON items (title, id) WHERE title IS NOT NULL;\n\
                 --> statement-breakpoint\n\
                 ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
                 DROP INDEX passing;",
            ),
        );
        assert_eq!(a.rows("things"), 1, "{route:?}");
    }
}

#[test]
fn deletes_and_dropped_columns_follow_a_rebuild_under_the_new_name() {
    for route in [Route::Open, Route::Apply] {
        let (a, b) = pair();
        a.store.write("DELETE FROM items");
        a.store.write("ALTER TABLE items ADD COLUMN extra TEXT");
        a.store.write("ALTER TABLE items DROP COLUMN extra");
        let rebuild = format!(
            "ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
             ALTER TABLE things RENAME TO __old;\n--> statement-breakpoint\n\
             CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, title TEXT);\n\
             --> statement-breakpoint\n\
             INSERT INTO things {COPY} __old;\n--> statement-breakpoint\n\
             DROP TABLE __old;"
        );
        let a = a.migrate(route, ("0002_things", &rebuild));
        let b = b.migrate(route, RENAME);
        let dropped =
            "SELECT table_name || '.' || column_name FROM haex_crdt_dropped_columns_no_sync";
        assert_eq!(a.store.text(dropped).as_deref(), Some("things.extra"));
        assert!(a.log().iter().all(verifies), "{route:?}");
        b.take(own_changes(&a.store.db, None));
        assert_eq!(b.rows("things"), 0, "{route:?}");
    }
}

#[test]
fn a_rename_that_leaves_an_unsupported_unique_index_is_undone_and_can_be_fixed() {
    const INDEX: &str = "CREATE UNIQUE INDEX bad ON items (title) WHERE title IS NOT NULL;\n\
                         --> statement-breakpoint\n\
                         ALTER TABLE items RENAME TO things;";
    for route in [Route::Open, Route::Apply] {
        let (a, _) = pair();
        a.source.add("0002_things", INDEX);
        let a = if route == Route::Open {
            let Store { db, fx } = a.store;
            drop(db);
            assert!(Database::open(fx.config.clone()).is_err());
            a.source.add("0002_things", RENAME.1);
            let db = Database::open(fx.config.clone()).unwrap();
            let store = Store { db, fx };
            Peer { store, ..a }
        } else {
            assert!(a.store.db.apply_migrations().is_err());
            assert_eq!(a.rows("items"), 1);
            a.migrate(route, ("0002_things", RENAME.1))
        };
        assert_eq!(a.rows("things"), 1, "{route:?}");
    }
}

#[test]
fn a_table_that_takes_the_name_of_a_dropped_one_does_not_take_its_deletes() {
    let swapped = format!(
        "ALTER TABLE items RENAME TO __old; ALTER TABLE notes RENAME TO items; \
         CREATE TABLE __new (id TEXT PRIMARY KEY NOT NULL, title TEXT); \
         INSERT INTO __new {COPY} items; DROP TABLE items; \
         ALTER TABLE __new RENAME TO items; DROP TABLE __old"
    );
    let takeovers = [
        "ALTER TABLE items RENAME TO __old; ALTER TABLE notes RENAME TO items; DROP TABLE __old",
        "DROP TABLE items; ALTER TABLE notes RENAME TO items",
        "ALTER TABLE items RENAME TO tmp; ALTER TABLE tmp RENAME TO items; DROP TABLE items; \
         ALTER TABLE notes RENAME TO items",
        "DROP TABLE items; ALTER TABLE notes RENAME TO items; ALTER TABLE items RENAME TO last",
        &swapped,
    ];
    for takeover in takeovers {
        let sql = takeover.replace("; ", ";\n--> statement-breakpoint\n");
        let table = if takeover.ends_with("last") {
            "last"
        } else {
            "items"
        };
        for route in ROUTES {
            if takeover == swapped && route == Route::Write {
                continue;
            }
            let (a, b) = pair();
            a.store.write("ALTER TABLE items ADD COLUMN extra TEXT");
            a.store.write("ALTER TABLE items DROP COLUMN extra");
            a.store.write("DELETE FROM items");
            let a = a.migrate(route, ("0002_takeover", &sql));
            let b = b.migrate(route, ("0002_takeover", &sql));
            assert_eq!(
                a.store
                    .count("SELECT COUNT(*) FROM haex_crdt_dropped_columns_no_sync"),
                0,
                "{route:?} {takeover}"
            );
            b.take(own_changes(&a.store.db, None));
            assert_eq!(b.rows(table), 1, "{route:?} {takeover}");
        }
    }
}

#[test]
fn a_table_that_gets_its_name_back_does_not_take_the_deletes_of_the_one_between() {
    const RETURN: (&str, &str) = (
        "0002_return",
        "ALTER TABLE items RENAME TO tmp;\n--> statement-breakpoint\n\
         ALTER TABLE notes RENAME TO items;\n--> statement-breakpoint\n\
         DROP TABLE items;\n--> statement-breakpoint\n\
         ALTER TABLE tmp RENAME TO items;",
    );
    for route in ROUTES {
        let (a, b) = pair();
        a.store
            .write("INSERT INTO items (id, title) VALUES ('b', 't')");
        b.take(own_changes(&a.store.db, None));
        a.store.write("DELETE FROM notes WHERE id = 'a'");
        a.store.write("DELETE FROM items WHERE id = 'b'");
        let (a, b) = (a.migrate(route, RETURN), b.migrate(route, RETURN));
        b.take(own_changes(&a.store.db, None));
        let left = b.store.text("SELECT group_concat(id) FROM items");
        assert_eq!(left.as_deref(), Some("a"), "{route:?}");
    }
}

#[test]
fn a_queued_delete_goes_with_its_table_and_those_of_the_new_one_stay() {
    const RETIRE: (&str, &str) = (
        "0003_retire",
        "DROP TABLE things;\n--> statement-breakpoint\nALTER TABLE notes RENAME TO things;",
    );
    for route in ROUTES {
        let (a, b) = pair();
        for table in ["items", "notes"] {
            a.store.write(&format!(
                "INSERT INTO {table} (id, title) VALUES ('b', 't')"
            ));
        }
        b.take(own_changes(&a.store.db, None));
        let cursor = a.cursor();
        a.store.write("DELETE FROM items WHERE id = 'a'");
        a.store.write("DELETE FROM notes WHERE id = 'b'");
        let a = a.migrate(route, RENAME).migrate(route, RETIRE);
        let b = b.migrate(route, RENAME).migrate(route, RETIRE);
        b.take(own_changes(&a.store.db, Some(&cursor)));
        let left = b.store.text("SELECT group_concat(id) FROM things");
        assert_eq!(left.as_deref(), Some("a"), "{route:?}");
    }
}
