//! A queued column ships, pages, applies, holds and progresses as a delivery
//! of the store that resends it, while its value, HLC and signature stay
//! the original write's (spec 003, R6, R9; T033).

use super::held_support::{flat, store, GrowingSource, Store};
use crate::crdt::hlc::{hlc_just_below, hlc_origin};
use crate::crdt::resend;
use crate::crdt::scanner::{paginate_changes, ColumnChange, ScanFilters};
use crate::error::Error;
use crate::{HeldReason, ProgressVector};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);

/// A store `a` holding row `r1` as written by store `b`, with both of its
/// columns queued for resend under one delivery HLC of `a`.
struct Resend {
    a: Store,
    b: Store,
    delivered_at: String,
}

fn resend_from_a() -> Resend {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, body) VALUES ('r1', 'from b', 'text')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    let delivered_at = a.db.hlc().new_timestamp().unwrap().to_string();
    queue(&a, "r1", &["title", "body"], &delivered_at);
    Resend { a, b, delivered_at }
}

fn queue(store: &Store, id: &str, columns: &[&str], delivered_at: &str) {
    let row_key = format!(r#"{{"id":"{id}"}}"#);
    store
        .db
        .with_locked_conn(|conn| {
            for column in columns {
                resend::queue_kept_against(conn, "items", &row_key, column, delivered_at, None)
                    .map_err(Error::from)?;
            }
            Ok(())
        })
        .unwrap();
}

fn scan(store: &Store, after: Option<&str>, filters: ScanFilters<'_>) -> Vec<ColumnChange> {
    store
        .db
        .scan_table_for_local_changes("items", after, filters)
        .unwrap()
}

fn resent(changes: &[ColumnChange]) -> Vec<&ColumnChange> {
    changes
        .iter()
        .filter(|c| c.delivered_at.is_some())
        .collect()
}

#[test]
fn a_queued_column_ships_as_stored_with_its_delivery_hlc() {
    let r = resend_from_a();
    let original = scan(&r.b, None, ScanFilters::default());

    let changes = scan(&r.a, None, ScanFilters::default());

    let resent = resent(&changes);
    assert_eq!(resent.len(), 2);
    for change in resent {
        assert_eq!(
            change.delivered_at.as_deref(),
            Some(r.delivered_at.as_str())
        );
        assert_eq!(change.delivery_hlc(), r.delivered_at);
        let written = original
            .iter()
            .find(|c| c.column_name == change.column_name)
            .unwrap();
        assert_eq!(change.value, written.value);
        assert_eq!(change.hlc_timestamp, written.hlc_timestamp);
        assert_eq!(change.sig, written.sig);
    }
}

#[test]
fn the_cursor_compares_the_delivery_hlc() {
    let r = resend_from_a();
    let below = hlc_just_below(&r.delivered_at).unwrap();

    assert_eq!(
        resent(&scan(&r.a, Some(&below), ScanFilters::default())).len(),
        2
    );
    assert!(resent(&scan(&r.a, Some(&r.delivered_at), ScanFilters::default())).is_empty());
}

#[test]
fn the_origin_filter_passes_a_resend_of_another_stores_write() {
    let r = resend_from_a();
    let own = ScanFilters {
        origin_node: Some(r.a.fx.device),
        ..Default::default()
    };

    let changes = scan(&r.a, None, own);

    // `b`'s write itself is not `a`'s to ship; its resend is.
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.delivered_at.is_some()));
    assert!(changes
        .iter()
        .all(|c| hlc_origin(&c.hlc_timestamp) == Some(r.b.fx.device)));
    let other = ScanFilters {
        origin_node: Some(r.b.fx.device),
        ..Default::default()
    };
    assert!(resent(&scan(&r.a, None, other)).is_empty());
}

#[test]
fn a_page_keeps_one_delivery_together() {
    let r = resend_from_a();
    r.a.write("INSERT INTO items (id, title) VALUES ('r2', 'later')");
    let changes = scan(&r.a, None, ScanFilters::default());

    // A budget of one byte holds the first delivery whole, nothing more.
    let (page, has_more) = paginate_changes(
        resent(&changes)
            .into_iter()
            .cloned()
            .chain(changes.iter().filter(|c| c.row_pks.contains("r2")).cloned())
            .collect(),
        1,
    );

    assert!(has_more);
    assert_eq!(page.len(), 2);
    assert!(page
        .iter()
        .all(|c| c.delivered_at.as_deref() == Some(r.delivered_at.as_str())));
}

#[test]
fn applying_a_resend_advances_the_delivering_store() {
    let r = resend_from_a();
    let own = ScanFilters {
        origin_node: Some(r.a.fx.device),
        ..Default::default()
    };
    let c = store(GrowingSource::with(&[ITEMS]));

    let outcome = c.db.apply_remote_changes(scan(&r.a, None, own)).unwrap();

    assert_eq!(outcome.report.applied, 2);
    assert_eq!(
        c.text("SELECT title FROM items WHERE id = 'r1'").as_deref(),
        Some("from b")
    );
    assert_eq!(
        c.db.progress().unwrap(),
        ProgressVector::from([(r.a.fx.device, r.delivered_at.clone())])
    );
}

#[test]
fn a_held_resend_is_stored_under_its_delivery_origin_and_hlc() {
    let r = resend_from_a();
    let own = ScanFilters {
        origin_node: Some(r.a.fx.device),
        ..Default::default()
    };
    // A store without the table holds the delivery whole.
    let c = store(GrowingSource::with(&[]));

    let outcome = c.db.apply_remote_changes(scan(&r.a, None, own)).unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    let held = c.held();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].origin, r.a.fx.device);
    assert_eq!(held[0].hlc, r.delivered_at);
    assert_eq!(held[0].reason, HeldReason::MissingTable("items".into()));
    assert_eq!(
        c.db.progress().unwrap(),
        ProgressVector::from([(r.a.fx.device, r.delivered_at.clone())])
    );
}
