//! A value queued for resend still ships after its column is renamed.

use super::renamed_columns::schema;
use super::resend_support::{seeded, write, Relay, NULLABLE};
use crate::table_names::TABLE_RESEND;

#[test]
fn a_rename_keeps_the_queued_resend_of_the_column() {
    const RENAME: &str = "ALTER TABLE items RENAME COLUMN body TO content";
    let stores = seeded(NULLABLE, 2);
    let (a, b) = (&stores[0], &stores[1]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let mut relay = Relay::new(&[a, b]);
    // B takes A's delete once, keeps the row and queues it for resend; then
    // both rename before B pushes.
    relay.push(0);
    relay.pull(1);
    schema(a, &[RENAME]).unwrap();
    schema(b, &[RENAME]).unwrap();

    relay.settle();

    let content = |db: &crate::Database| -> Vec<(String, Option<String>)> {
        db.read(|ro| {
            ro.query_map("SELECT id, content FROM items", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(crate::Error::from)
        })
        .unwrap()
    };
    assert_eq!(content(b), vec![("a".into(), Some("b".into()))]);
    assert_eq!(content(a), content(b));
}

#[test]
fn a_rename_to_a_local_name_drops_the_queued_resend() {
    let stores = seeded(NULLABLE, 1);
    let db = &stores[0];
    db.with_locked_conn(|conn| {
        for column in ["title", "body"] {
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {TABLE_RESEND} \
                     (table_name, row_pks, column_name, delivered_at) \
                     VALUES ('items', '{{\"id\":\"a\"}}', ?1, '1/1')"
                ),
                [column],
            )?;
        }
        Ok(())
    })
    .unwrap();

    schema(
        db,
        &["ALTER TABLE items RENAME COLUMN Body TO body_no_sync"],
    )
    .unwrap();

    let queued: Vec<String> = db
        .with_locked_conn(|conn| {
            let mut stmt = conn.prepare(&format!("SELECT column_name FROM {TABLE_RESEND}"))?;
            let names = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(names)
        })
        .unwrap();
    assert_eq!(queued, ["title"]);
}
