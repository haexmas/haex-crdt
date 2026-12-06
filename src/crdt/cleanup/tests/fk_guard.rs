//! FK-guard mechanics: the RAII guard and the closure form
//! [`with_fk_disabled`], including panic-safety and nesting.

use super::*;

fn fk_state(conn: &Connection) -> bool {
    conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
        .unwrap()
        == 1
}

#[test]
fn foreign_key_guard_disables_on_construction() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    assert!(fk_state(&conn));

    let _guard = ForeignKeyGuard::disable(&conn).unwrap();
    assert!(!fk_state(&conn));
}

#[test]
fn foreign_key_guard_reenables_on_drop_via_block_end() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    {
        let _guard = ForeignKeyGuard::disable(&conn).unwrap();
        assert!(!fk_state(&conn));
    }
    assert!(fk_state(&conn));
}

#[test]
fn foreign_key_guard_preserves_initially_disabled_state_and_nesting() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();
    assert!(!fk_state(&conn));

    {
        let _outer = ForeignKeyGuard::disable(&conn).unwrap();
        {
            let _inner = ForeignKeyGuard::disable(&conn).unwrap();
            assert!(!fk_state(&conn));
        }
        assert!(!fk_state(&conn));
    }
    assert!(!fk_state(&conn));
}

#[test]
fn foreign_key_guard_reenables_on_early_return_via_question_mark() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();

    fn body(conn: &Connection) -> Result<(), rusqlite::Error> {
        let _guard = ForeignKeyGuard::disable(conn)?;
        conn.execute("INVALID SQL", [])?;
        Ok(())
    }
    assert!(body(&conn).is_err());
    assert!(
        fk_state(&conn),
        "FK must be re-enabled even when body returns Err via `?`"
    );
}

#[test]
fn with_fk_disabled_observes_fk_off_inside_body() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    let _: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |c| {
        assert!(!fk_state(c));
        Ok(())
    });
}

#[test]
fn with_fk_disabled_reenables_on_ok_and_err() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();

    let _: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |_| Ok(()));
    assert!(fk_state(&conn));

    let err: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |c| {
        c.execute("INVALID SQL", [])?;
        Ok(())
    });
    assert!(err.is_err());
    assert!(fk_state(&conn));
}

#[test]
fn with_fk_disabled_reenables_on_panic() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();

    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |_| panic!("simulated"));
    }));
    assert!(payload.is_err(), "panic must propagate");
    assert!(fk_state(&conn), "FK must be re-enabled after a panic");
}

#[test]
fn with_fk_disabled_preserves_initially_disabled_state_on_ok_err_and_panic() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();
    assert!(!fk_state(&conn));

    let _: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |_| Ok(()));
    assert!(!fk_state(&conn));

    let err: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |c| {
        c.execute("INVALID SQL", [])?;
        Ok(())
    });
    assert!(err.is_err());
    assert!(!fk_state(&conn));

    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |_| panic!("simulated"));
    }));
    assert!(payload.is_err(), "panic must propagate");
    assert!(!fk_state(&conn));
}

#[test]
fn with_fk_disabled_preserves_outer_disabled_scope_when_nested() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();

    let result: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |outer| {
        assert!(!fk_state(outer));
        with_fk_disabled(outer, |inner| {
            assert!(!fk_state(inner));
            Ok::<(), rusqlite::Error>(())
        })?;
        assert!(!fk_state(outer));
        Ok(())
    });

    result.unwrap();
    assert!(fk_state(&conn));
}

#[test]
fn with_fk_disabled_transaction_pattern_works() {
    // Verifies the crate's real call shape works: open a tx, do stuff, commit.
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", [])
        .unwrap();

    let result: Result<(), rusqlite::Error> = with_fk_disabled(&mut conn, |c| {
        let tx = c.transaction()?;
        tx.execute("INSERT INTO t (id) VALUES (1)", [])?;
        tx.commit()?;
        Ok(())
    });
    result.unwrap();
    assert!(fk_state(&conn));
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}
