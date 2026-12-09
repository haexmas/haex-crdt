use rusqlite::types::Value;
use rusqlite::Connection;
use uuid::Uuid;

use super::{derived_id, register_derived_id_udf};

/// The DNS namespace of RFC 9562, so the vectors can be checked with any
/// UUID version 5 implementation over the JSON spelled in each comment.
const NS: Uuid = Uuid::from_u128(0x6ba7b810_9dad_11d1_80b4_00c04fd430c8);

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

fn id(values: &[Value]) -> String {
    derived_id(&NS, values).unwrap().to_string()
}

fn sql_id(values: &[Value]) -> String {
    let conn = Connection::open_in_memory().unwrap();
    register_derived_id_udf(&conn).unwrap();
    let marks: String = (0..values.len()).map(|i| format!(", ?{}", i + 2)).collect();
    let sql = format!("SELECT crdt_derived_id(?1{marks})");
    let mut params = vec![text(&NS.to_string())];
    params.extend(values.iter().cloned());
    conn.query_row(&sql, rusqlite::params_from_iter(params), |r| r.get(0))
        .unwrap()
}

fn sql_error(sql: &str) -> String {
    let conn = Connection::open_in_memory().unwrap();
    register_derived_id_udf(&conn).unwrap();
    conn.query_row(sql, [], |r| r.get::<_, String>(0))
        .unwrap_err()
        .to_string()
}

#[test]
fn every_type_gives_its_fixed_id() {
    let vectors = [
        // ["theme"]
        (vec![text("theme")], "b7d477db-4bc0-5da0-8382-735049582545"),
        // [42]
        (
            vec![Value::Integer(42)],
            "890a65b9-0106-5a96-86c0-b72387d6e4e4",
        ),
        // [1.5]
        (
            vec![Value::Real(1.5)],
            "90e12e55-dded-5414-93ae-de94e05cdddc",
        ),
        // [null]
        (vec![Value::Null], "a9e6a3f9-2dc1-52c7-86a6-a2b0c0b82bf5"),
        // [{"$blob_hex":"deadbeef"}]
        (
            vec![Value::Blob(vec![0xde, 0xad, 0xbe, 0xef])],
            "a08b3b1b-ed80-5a1e-898f-5ad5d90411fa",
        ),
        // ["Grüße"]
        (vec![text("Grüße")], "16b045ae-4826-5625-beb2-729798ead0ee"),
        // ["00000000-0000-0000-0000-000000000000","models.context.llama3:8b"]
        (
            vec![
                text("00000000-0000-0000-0000-000000000000"),
                text("models.context.llama3:8b"),
            ],
            "615efff2-c2d6-5c1b-aca4-dfa136a6fdf7",
        ),
    ];
    for (values, expected) in vectors {
        assert_eq!(id(&values), expected, "{values:?}");
        assert_eq!(sql_id(&values), expected, "{values:?} in SQL");
    }
}

#[test]
fn text_and_integer_of_the_same_digits_differ() {
    assert_eq!(id(&[text("1")]), "43bd5f19-990a-5b32-b1e3-e4ef9280330d");
    assert_eq!(
        id(&[Value::Integer(1)]),
        "87596be1-7b91-54c9-8e07-1892754b6d8c"
    );
}

#[test]
fn value_boundaries_are_kept() {
    assert_eq!(
        id(&[text("ab"), text("c")]),
        "68f32868-d2d1-5f46-b3a0-5dc54c49bc91"
    );
    assert_eq!(
        id(&[text("a"), text("bc")]),
        "34a5d83e-c16e-56fe-9dd2-b9ce439329f7"
    );
}

#[test]
fn a_blob_differs_from_the_text_of_its_hex() {
    assert_ne!(id(&[Value::Blob(vec![0xde, 0xad])]), id(&[text("dead")]));
}

#[test]
fn two_namespaces_give_two_ids() {
    let other = Uuid::from_u128(0x6ba7b811_9dad_11d1_80b4_00c04fd430c8);
    let values = [text("theme")];
    assert_ne!(
        derived_id(&NS, &values).unwrap(),
        derived_id(&other, &values).unwrap()
    );
}

#[test]
fn no_values_and_unspellable_values_are_errors() {
    assert!(derived_id(&NS, &[]).is_err());
    assert!(derived_id(&NS, &[Value::Real(f64::NAN)]).is_err());
    assert!(derived_id(&NS, &[Value::Real(f64::INFINITY)]).is_err());
}

#[test]
fn the_sql_function_refuses_a_bad_namespace_and_a_missing_value() {
    let ns = NS.to_string();
    assert!(sql_error("SELECT crdt_derived_id()").contains("UUID"));
    assert!(sql_error("SELECT crdt_derived_id('not a uuid', 'x')").contains("UUID"));
    assert!(sql_error("SELECT crdt_derived_id(42, 'x')").contains("UUID"));
    assert!(sql_error(&format!("SELECT crdt_derived_id('{ns}')")).contains("at least one value"));
}

#[test]
fn the_sql_function_may_back_an_index() {
    let conn = Connection::open_in_memory().unwrap();
    register_derived_id_udf(&conn).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE t (a TEXT, b TEXT);
         CREATE UNIQUE INDEX t_id ON t (crdt_derived_id('{NS}', a, b));
         INSERT INTO t VALUES ('x', 'y');"
    ))
    .unwrap();
    assert!(conn.execute("INSERT INTO t VALUES ('x', 'y')", []).is_err());
}
