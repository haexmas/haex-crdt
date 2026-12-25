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

    // Asked for, but not received before the pull ends.
    begin_pull(&conn).unwrap();
    assert_eq!(served(&conn).unwrap()[&origin], "49/1");

    finish_pull(
        &conn,
        &ProgressVector::from([(origin, "100/1".to_string())]),
    )
    .unwrap();
    assert_eq!(served(&conn).unwrap()[&origin], "100/1");
}

/// Progress at 100 with a group refused at 50, asked for by a pull.
fn requested_below_progress() -> (Connection, Uuid) {
    let conn = conn();
    let origin = Uuid::new_v4();
    advance(&conn, &at(origin, "100/1")).unwrap();
    set_floor(&conn, origin, "50/1").unwrap();
    begin_pull(&conn).unwrap();
    (conn, origin)
}

fn at(origin: Uuid, hlc: &str) -> ProgressVector {
    ProgressVector::from([(origin, hlc.to_string())])
}

#[test]
fn a_pending_request_does_not_limit_progress() {
    let (conn, origin) = requested_below_progress();

    advance(&conn, &at(origin, "200/1")).unwrap();

    assert_eq!(read(&conn).unwrap()[&origin], "200/1");
    assert_eq!(begin_pull(&conn).unwrap()[&origin], "49/1");
}

#[test]
fn a_completed_pull_closes_the_request() {
    let (conn, origin) = requested_below_progress();

    finish_pull(&conn, &at(origin, "50/1")).unwrap();

    assert_eq!(begin_pull(&conn).unwrap()[&origin], "100/1");
}

#[test]
fn a_peer_that_did_not_reach_the_request_leaves_it_open() {
    let (conn, origin) = requested_below_progress();

    finish_pull(&conn, &at(origin, "49/1")).unwrap();
    finish_pull(&conn, &ProgressVector::new()).unwrap();

    assert_eq!(begin_pull(&conn).unwrap()[&origin], "49/1");
}

#[test]
fn a_newer_change_from_elsewhere_during_the_pull_leaves_the_request_open() {
    let (conn, origin) = requested_below_progress();

    advance(&conn, &at(origin, "200/1")).unwrap();
    finish_pull(&conn, &at(origin, "49/1")).unwrap();

    assert_eq!(begin_pull(&conn).unwrap()[&origin], "49/1");
    assert_eq!(served(&conn).unwrap()[&origin], "49/1");
}

#[test]
fn a_group_refused_again_stays_requested() {
    let (conn, origin) = requested_below_progress();

    set_floor(&conn, origin, "50/1").unwrap();
    finish_pull(&conn, &at(origin, "200/1")).unwrap();

    assert_eq!(begin_pull(&conn).unwrap()[&origin], "49/1");
}

#[test]
fn a_later_refusal_stays_requested_across_an_interrupted_pull() {
    let (conn, origin) = requested_below_progress();
    // The pull brings 50/1, refuses 80/1 and stops.
    set_floor(&conn, origin, "80/1").unwrap();
    begin_pull(&conn).unwrap();

    finish_pull(&conn, &at(origin, "60/1")).unwrap();
    assert_eq!(served(&conn).unwrap()[&origin], "49/1");
    assert_eq!(begin_pull(&conn).unwrap()[&origin], "49/1");

    finish_pull(&conn, &at(origin, "80/1")).unwrap();
    assert_eq!(begin_pull(&conn).unwrap()[&origin], "100/1");
    // A later refusal is judged on its own.
    set_floor(&conn, origin, "30/1").unwrap();
    begin_pull(&conn).unwrap();
    finish_pull(&conn, &at(origin, "30/1")).unwrap();
    assert_eq!(begin_pull(&conn).unwrap()[&origin], "100/1");
}

#[test]
fn a_later_refusal_takes_over_from_a_satisfied_request() {
    let (conn, origin) = requested_below_progress();

    set_floor(&conn, origin, "80/1").unwrap();
    finish_pull(&conn, &at(origin, "200/1")).unwrap();

    assert_eq!(begin_pull(&conn).unwrap()[&origin], "79/1");
}
