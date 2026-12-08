//! `Database::open` failure paths: a wrong key, a missing file without
//! `create_if_missing`, and a path whose directory does not exist. Each
//! failure must name its cause and leave nothing behind that blocks a
//! later, correct open.

use super::*;
use crate::db::error::DatabaseError;

fn open_err(config: DatabaseConfig) -> crate::Error {
    match Database::open(config) {
        Err(err) => err,
        Ok(_) => panic!("open must fail"),
    }
}

#[test]
fn a_wrong_key_is_refused_and_the_right_key_still_opens_the_data() {
    let fx = Fixture::with_source(source(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
    )]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'kept')", &[]))
        .unwrap();
    drop(db);

    let err = open_err(DatabaseConfig {
        key: SqlCipherKey::new("not-the-key"),
        ..fx.config.clone()
    });
    assert_eq!(
        err.sqlite_error()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::NotADatabase),
        "a wrong key must surface SQLite's NotADatabase code, got {err:?}"
    );

    let db = Database::open(fx.config).expect("the failed open must not hold the lock");
    let title: String = db
        .read(|ro| {
            ro.query_row("SELECT title FROM items WHERE id = 'a'", [], |r| r.get(0))
                .map_err(Error::from)
        })
        .unwrap();
    assert_eq!(title, "kept");
}

#[test]
fn a_missing_file_without_create_if_missing_is_refused_and_not_created() {
    let fx = Fixture::new();
    let err = open_err(DatabaseConfig {
        create_if_missing: false,
        ..fx.config.clone()
    });

    assert!(
        matches!(
            err,
            crate::Error::Database(DatabaseError::ConnectionFailed { .. })
        ),
        "expected ConnectionFailed, got {err:?}"
    );
    assert!(
        !fx.config.path.exists(),
        "the database file must not be created"
    );
}

#[test]
fn a_path_in_a_missing_directory_is_refused_with_an_io_error() {
    let fx = Fixture::new();
    let path = fx
        .config
        .path
        .parent()
        .unwrap()
        .join("missing")
        .join("x.db");

    let err = open_err(DatabaseConfig { path, ..fx.config });

    match err {
        crate::Error::Database(DatabaseError::IoError { source, .. }) => {
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("expected IoError, got {other:?}"),
    }
}
