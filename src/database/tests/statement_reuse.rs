//! A statement text that comes again within a transaction is not parsed,
//! rewritten or compiled again, and gives what it gave before (spec 009,
//! US1, FR-001 to FR-005, SC-003).

use rusqlite::params;
use serde_json::{Map, Value as JsonValue};

use super::super::*;
use super::signed_writes::assert_all_signed;
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const NOTES: (&str, &str) = (
    "0002_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, text TEXT);",
);

const INSERT_ITEM: &str = "INSERT INTO items (id, title, body) VALUES (?1, ?2, ?3)";

fn open() -> (Fixture, Database) {
    let fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    let db = Database::open(fx.config.clone()).unwrap();
    (fx, db)
}

/// The row HLC and the column-HLC map of one row.
fn meta(db: &Database, table: &str, id: &str) -> (String, Map<String, JsonValue>) {
    let (hlc, map): (String, String) = db
        .read(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN} FROM {table} \
                         WHERE id = ?1"
                    ),
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(DatabaseError::from)?)
        })
        .unwrap();
    (hlc, serde_json::from_str(&map).unwrap())
}

fn database_error(error: Error) -> DatabaseError {
    match error {
        Error::Database(error) => error,
        other => panic!("not a database error: {other:?}"),
    }
}

/// FR-005: a statement that writes no row does not leave the transaction
/// with an HLC of its own; every row and column of the transaction carries
/// the same one.
#[test]
fn a_transaction_stamps_one_hlc_after_a_statement_that_writes_no_row() {
    let (_fx, db) = open();
    db.write(|tx| {
        tx.execute(
            "UPDATE items SET body = 'x' WHERE id = 'missing'",
            params![],
        )?;
        tx.execute(INSERT_ITEM, params!["a", "t", "b"])?;
        tx.execute(
            "INSERT INTO notes (id, text) VALUES (?1, ?2)",
            params!["n", "t"],
        )?;
        tx.execute(
            "UPDATE items SET body = 'x' WHERE id = 'missing'",
            params![],
        )?;
        tx.execute(INSERT_ITEM, params!["b", "t", "b"])?;
        Ok(())
    })
    .unwrap();

    let (hlc, _) = meta(&db, "items", "a");
    for (table, id) in [("items", "a"), ("items", "b"), ("notes", "n")] {
        let (row_hlc, columns) = meta(&db, table, id);
        assert_eq!(row_hlc, hlc, "{table}.{id}");
        assert!(
            columns.values().all(|c| c.as_str() == Some(hlc.as_str())),
            "{table}.{id}: {columns:?}"
        );
    }
}

/// US1-1: the same `INSERT` with different parameters writes, stamps and
/// signs every row, and its result is the one of distinct texts.
#[test]
fn a_repeated_insert_writes_stamps_and_signs_every_row() {
    let (_fx, repeated) = open();
    let (_fx2, distinct) = open();
    repeated
        .write(|tx| {
            (0..300).try_for_each(|n| {
                tx.execute(INSERT_ITEM, params![format!("r{n}"), "t", n.to_string()])
                    .map(|_| ())
            })
        })
        .unwrap();
    distinct
        .write(|tx| {
            (0..300).try_for_each(|n| {
                let sql = format!("{INSERT_ITEM}{}", " ".repeat(n));
                tx.execute(&sql, params![format!("r{n}"), "t", n.to_string()])
                    .map(|_| ())
            })
        })
        .unwrap();

    let shipped = |db: &Database| {
        let mut changes: Vec<_> = assert_all_signed(db)
            .into_iter()
            .map(|c| (c.row_pks.to_string(), c.column_name, c.value))
            .collect();
        changes.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        changes
    };
    let changes = shipped(&repeated);
    assert_eq!(changes.len(), 600);
    assert_eq!(changes, shipped(&distinct));
}

/// US1-2: a schema change between two runs of a statement is seen by the
/// second run.
#[test]
fn a_schema_change_between_two_runs_is_seen_by_the_second() {
    let (_fx, db) = open();
    db.write(|tx| {
        tx.execute(INSERT_ITEM, params!["a", "t", "b"])?;
        assert!(tx.reused_statements() > 0);
        tx.execute("ALTER TABLE items ADD COLUMN note TEXT", params![])?;
        assert_eq!(tx.reused_statements(), 0);
        tx.execute(INSERT_ITEM, params!["b", "t", "b"])?;
        tx.execute(
            "UPDATE items SET note = ?1 WHERE id = ?2",
            params!["n", "b"],
        )?;
        tx.execute("ALTER TABLE items RENAME COLUMN body TO text", params![])?;
        let err = tx
            .execute(INSERT_ITEM, params!["c", "t", "b"])
            .expect_err("body was renamed");
        assert!(err.to_string().contains("body"), "{err}");
        tx.execute(
            "INSERT INTO items (id, title, text) VALUES (?1, ?2, ?3)",
            params!["c", "t", "b"],
        )?;
        Ok(())
    })
    .unwrap();

    let (hlc, columns) = meta(&db, "items", "b");
    assert_eq!(columns["note"], JsonValue::String(hlc.clone()));
    assert_eq!(columns["text"], JsonValue::String(hlc));
    let (_, columns) = meta(&db, "items", "c");
    assert!(columns.contains_key("text") && !columns.contains_key("body"));
    assert_all_signed(&db);
}

/// US1-3: a statement the crate refuses is refused on every call.
#[test]
fn a_refused_statement_is_refused_on_every_call() {
    let (_fx, db) = open();
    db.write(|tx| {
        tx.execute(INSERT_ITEM, params!["a", "t", "b"])?;
        for _ in 0..3 {
            let err = tx
                .execute("UPDATE items SET id = ?1 WHERE id = ?2", params!["z", "a"])
                .expect_err("a key update is refused");
            assert!(
                matches!(
                    database_error(err),
                    DatabaseError::UnsupportedStatement { .. }
                ),
                "key update"
            );
            let err = tx
                .execute(
                    &format!("UPDATE items SET {HLC_TIMESTAMP_COLUMN} = 'x' WHERE id = ?1"),
                    params!["a"],
                )
                .expect_err("a meta-column write is refused");
            assert!(
                matches!(
                    database_error(err),
                    DatabaseError::CrdtMetaColumnWriteForbidden { .. }
                ),
                "meta column"
            );
        }
        Ok(())
    })
    .unwrap();
    assert_all_signed(&db);
}

/// US1-4: the size limit is charged on every call; the run that crosses
/// it fails there and the earlier runs stay, signed.
#[test]
fn a_repeated_statement_is_charged_on_every_call() {
    let mut fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    fx.config.max_transaction_bytes = 100;
    let db = Database::open(fx.config.clone()).unwrap();
    let body = "x".repeat(40);
    db.write(|tx| {
        tx.execute(INSERT_ITEM, params!["a", "t", body])?;
        tx.execute(INSERT_ITEM, params!["b", "t", body])?;
        let err = tx
            .execute(INSERT_ITEM, params!["c", "t", body])
            .expect_err("the third run crosses the limit");
        assert!(
            matches!(
                database_error(err),
                DatabaseError::TransactionTooLarge { .. }
            ),
            "size"
        );
        Ok(())
    })
    .unwrap();

    let ids: Vec<String> = db
        .read(|conn| {
            Ok(conn
                .query_map("SELECT id FROM items ORDER BY id", [], |row| row.get(0))
                .map_err(DatabaseError::from)?)
        })
        .unwrap();
    assert_eq!(ids, ["a", "b"]);
    assert_all_signed(&db);
}

/// A statement compiled and cached outside a guard is checked by the guard
/// when a guarded call runs it: setting the authorizer expires every
/// compiled statement, so SQLite compiles it again under the guard.
#[test]
fn a_statement_compiled_before_a_guard_is_checked_by_the_guard() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::Arc;

    const READ: &str = "SELECT title FROM items WHERE id = ?1";
    let (_fx, db) = open();
    db.write(|tx| tx.execute(INSERT_ITEM, params!["a", "t", "b"]))
        .unwrap();
    let title = |row: &rusqlite::Row<'_>| row.get::<_, String>(0);
    db.write(|tx| tx.query_row(READ, params!["a"], title))
        .unwrap();
    db.read(|conn| {
        Ok(conn
            .query_row(READ, ["a"], title)
            .map_err(DatabaseError::from)?)
    })
    .unwrap();

    let deny_items = SqlGuard {
        authorizer: Arc::new(|context: &AuthContext<'_>| match context.action {
            AuthAction::Read {
                table_name: "items",
                ..
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }),
        progress: None,
        max_value_bytes: None,
    };
    let denied =
        |error: Error| matches!(database_error(error), DatabaseError::SqlGuardDenied { .. });
    let err = db
        .write_guarded(&deny_items, |tx| tx.query_row(READ, params!["a"], title))
        .unwrap_err();
    assert!(denied(err), "guarded write");
    let err = db
        .read_guarded(&deny_items, |conn| {
            conn.query_with_columns(READ, ["a"], title)
        })
        .unwrap_err();
    assert!(denied(err), "guarded read");
}

/// US1-5: a verbatim copy forgets every kept statement, as a schema
/// statement does.
#[test]
fn a_verbatim_copy_forgets_the_kept_statements() {
    use rusqlite::hooks::{AuthContext, Authorization};
    use std::sync::Arc;

    let (_fx, db) = open();
    let allow_all = SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    };
    let schema_mode = GuardedWriteOptions {
        schema_mode: true,
        local: false,
    };
    db.write_guarded_with(&allow_all, schema_mode, |tx| {
        tx.execute(INSERT_ITEM, params!["a", "t", "b"])?;
        assert!(tx.reused_statements() > 0);
        tx.copy_rows_verbatim(
            "INSERT INTO notes (id, text) SELECT id, title FROM items",
            params![],
        )?;
        assert_eq!(tx.reused_statements(), 0);
        tx.execute(INSERT_ITEM, params!["b", "t", "b"])?;
        Ok(())
    })
    .unwrap();
    assert_all_signed(&db);
}

/// A query run again after a schema change reports the columns the table
/// has now, also when it returns no row.
#[test]
fn a_repeated_query_reports_the_columns_after_a_schema_change() {
    let (_fx, db) = open();
    let columns = |tx: &mut CrdtTransaction<'_>, sql: &str| -> Result<Vec<String>> {
        Ok(tx.query_with_columns(sql, params![], |_| Ok(()))?.columns)
    };
    db.write(|tx| {
        let before = columns(tx, "SELECT * FROM notes")?;
        tx.execute("ALTER TABLE notes ADD COLUMN extra TEXT", params![])?;
        let after = columns(tx, "SELECT * FROM notes")?;
        assert!(!before.contains(&"extra".to_string()), "{before:?}");
        assert!(after.contains(&"extra".to_string()), "{after:?}");
        tx.execute(
            "INSERT INTO notes (id, text) VALUES (?1, ?2)",
            params!["n", "t"],
        )?;
        tx.execute("ALTER TABLE notes ADD COLUMN more TEXT", params![])?;
        let rows = tx.query_with_columns("SELECT * FROM notes", params![], |_| Ok(()))?;
        assert_eq!(rows.rows.len(), 1);
        assert!(
            rows.columns.contains(&"more".to_string()),
            "{:?}",
            rows.columns
        );
        Ok(())
    })
    .unwrap();
}
