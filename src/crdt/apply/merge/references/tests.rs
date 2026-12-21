use super::{active_owner, ForeignKey, Key};
use rusqlite::Connection;
use serde_json::json;

#[test]
fn a_historical_key_owned_by_another_live_row_is_not_the_survivor() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE people (id TEXT PRIMARY KEY, alias TEXT UNIQUE); \
         CREATE TABLE cards (id TEXT PRIMARY KEY, alias TEXT REFERENCES people(alias)); \
         INSERT INTO people VALUES ('survivor', NULL), ('new-owner', 'blue'); \
         INSERT INTO cards VALUES ('card', 'blue');",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    let fk = ForeignKey {
        child: "cards".into(),
        parent: "people".into(),
        from: vec!["alias".into()],
        to: vec!["alias".into()],
    };
    let survivor: Key = [
        ("id".into(), json!("survivor")),
        ("alias".into(), json!(null)),
    ]
    .into_iter()
    .collect();

    assert!(active_owner(&tx, "people", &fk, &[json!("blue")], &survivor).unwrap());
    let child: Option<String> = tx
        .query_row("SELECT alias FROM cards WHERE id = 'card'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(child.as_deref(), Some("blue"));
}
