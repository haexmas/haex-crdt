use rusqlite::Connection;
use uuid::Uuid;

use super::*;
use crate::db::migrations::run_migrations;
use crate::migration::StaticMigrationSource;

fn conn() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &StaticMigrationSource(Default::default())).unwrap();
    conn
}

#[test]
fn advance_only_raises() {
    let conn = conn();
    let origin = Uuid::new_v4();
    advance(&conn, &ProgressVector::from([(origin, "20/1".to_string())])).unwrap();
    advance(&conn, &ProgressVector::from([(origin, "9/1".to_string())])).unwrap();

    assert_eq!(read(&conn).unwrap()[&origin], "20/1");
}

#[test]
fn a_floor_caps_progress_until_the_next_pull() {
    let conn = conn();
    let origin = Uuid::new_v4();
    advance(&conn, &ProgressVector::from([(origin, "5/1".to_string())])).unwrap();
    set_floor(&conn, origin, "10/1").unwrap();
    set_floor(&conn, origin, "12/1").unwrap();

    advance(&conn, &ProgressVector::from([(origin, "30/1".to_string())])).unwrap();
    assert_eq!(
        read(&conn).unwrap()[&origin],
        "9/1",
        "just below the lowest floor"
    );

    begin_pull(&conn).unwrap();
    advance(&conn, &ProgressVector::from([(origin, "30/1".to_string())])).unwrap();
    assert_eq!(read(&conn).unwrap()[&origin], "30/1");
}

#[test]
fn an_origin_without_progress_is_not_in_the_vector() {
    let conn = conn();
    set_floor(&conn, Uuid::new_v4(), "10/1").unwrap();

    assert!(read(&conn).unwrap().is_empty());
}

#[test]
fn a_floor_caps_the_served_progress_even_below_the_stored_one() {
    let conn = conn();
    let origin = Uuid::new_v4();
    advance(
        &conn,
        &ProgressVector::from([(origin, "100/1".to_string())]),
    )
    .unwrap();
    // A pull that asked from below a group refetched here refused one at its scope's limit.
    set_floor(&conn, origin, "50/1").unwrap();

    assert_eq!(read(&conn).unwrap()[&origin], "100/1");
    assert_eq!(served(&conn).unwrap()[&origin], "49/1");

    begin_pull(&conn).unwrap();
    assert_eq!(served(&conn).unwrap()[&origin], "100/1");
}
