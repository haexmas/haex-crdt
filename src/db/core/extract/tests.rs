use super::*;

#[test]
fn extracts_simple_select() {
    assert_eq!(
        extract_table_names_from_sql("SELECT * FROM users").unwrap(),
        vec!["users"]
    );
}

#[test]
fn extracts_select_with_join_in_from_order() {
    assert_eq!(
        extract_table_names_from_sql(
            "SELECT u.name, p.title FROM users u JOIN posts p ON u.id = p.user_id"
        )
        .unwrap(),
        vec!["users", "posts"]
    );
}

#[test]
fn extracts_insert_and_insert_select_source() {
    assert_eq!(
        extract_table_names_from_sql("INSERT INTO dst (id) SELECT id FROM src").unwrap(),
        vec!["dst", "src"]
    );
}

#[test]
fn extracts_update_and_delete() {
    assert_eq!(
        extract_table_names_from_sql("UPDATE users SET name = ? WHERE id = ?").unwrap(),
        vec!["users"]
    );
    assert_eq!(
        extract_table_names_from_sql("DELETE FROM users WHERE id = ?").unwrap(),
        vec!["users"]
    );
}

#[test]
fn extracts_from_ddl_statements() {
    assert_eq!(
        extract_table_names_from_sql("CREATE TABLE new_t (id INTEGER)").unwrap(),
        vec!["new_t"]
    );
    assert_eq!(
        extract_table_names_from_sql("ALTER TABLE t ADD COLUMN a TEXT").unwrap(),
        vec!["t"]
    );
    assert_eq!(
        extract_table_names_from_sql("DROP TABLE t").unwrap(),
        vec!["t"]
    );
    assert_eq!(
        extract_table_names_from_sql("CREATE INDEX i ON t (a)").unwrap(),
        vec!["t"]
    );
}

#[test]
fn recurses_into_from_subquery() {
    assert_eq!(
        extract_table_names_from_sql("SELECT * FROM (SELECT id FROM users) AS sub").unwrap(),
        vec!["users"]
    );
}

#[test]
fn recurses_into_where_subquery_and_in_subquery() {
    let out = extract_table_names_from_sql(
        "SELECT u.name FROM users u WHERE u.id IN (SELECT id FROM active_ids)",
    )
    .unwrap();
    assert!(out.contains(&"users".to_string()));
    assert!(out.contains(&"active_ids".to_string()));
}

#[test]
fn recurses_into_where_between_subquery() {
    let out = extract_table_names_from_sql(
        "SELECT u.name FROM users u \
         WHERE u.created_at > (SELECT MIN(created_at) FROM sessions)",
    )
    .unwrap();
    assert!(out.contains(&"users".to_string()));
    assert!(out.contains(&"sessions".to_string()));
}

#[test]
fn primary_table_returns_first_reference() {
    assert_eq!(
        extract_primary_table_name_from_sql(
            "SELECT u.name FROM users u JOIN posts p ON u.id = p.user_id"
        )
        .unwrap(),
        Some("users".to_string())
    );
    assert_eq!(
        extract_primary_table_name_from_sql("SELECT 1").unwrap(),
        None
    );
}

#[test]
fn invalid_sql_surfaces_parse_error() {
    assert!(extract_table_names_from_sql("INVALID SQL").is_err());
}

#[test]
fn reports_tables_read_anywhere_in_the_statement() {
    for sql in [
        "SELECT (SELECT a FROM other) FROM mine",
        "WITH x AS (SELECT * FROM other) SELECT * FROM x, mine",
        "SELECT * FROM mine JOIN mine AS m ON m.a IN (SELECT a FROM other)",
        "SELECT * FROM mine WHERE coalesce((SELECT a FROM other), 0) = 1",
        "SELECT * FROM mine ORDER BY (SELECT a FROM other)",
        "DELETE FROM mine WHERE (SELECT a FROM other) IS NULL",
        "INSERT INTO mine (a) VALUES ((SELECT a FROM other))",
    ] {
        let tables = extract_table_names_from_sql(sql).unwrap();
        assert!(tables.iter().any(|t| t == "other"), "{sql}: {tables:?}");
    }
}

fn names(sql: &str) -> Vec<String> {
    extract_table_names_from_sql(sql).unwrap()
}

#[test]
fn the_target_or_first_from_table_leads() {
    assert_eq!(
        names("SELECT (SELECT a FROM other) FROM mine"),
        ["mine", "other"]
    );
    assert_eq!(
        names("WITH x AS (SELECT * FROM other) SELECT * FROM x, mine"),
        ["mine", "other"]
    );
    assert_eq!(
        names("UPDATE mine SET a = (SELECT a FROM other)"),
        ["mine", "other"]
    );
    assert_eq!(
        names("WITH x AS (SELECT a FROM other) DELETE FROM mine WHERE a IN (SELECT a FROM x)"),
        ["mine", "other"]
    );
}

#[test]
fn a_common_table_expression_shadows_only_inside_its_query() {
    assert_eq!(
        names("SELECT * FROM (WITH x AS (SELECT 1) SELECT * FROM x) AS s, x"),
        ["x"]
    );
    assert_eq!(
        names("SELECT (WITH t AS (SELECT 1) SELECT * FROM t) FROM mine JOIN t"),
        ["mine", "t"]
    );
    assert_eq!(
        names("WITH x AS (SELECT * FROM y), y AS (SELECT 1) SELECT * FROM X"),
        Vec::<String>::new()
    );
    assert_eq!(
        names("WITH x AS (SELECT 1) SELECT * FROM main.x"),
        ["main.x"]
    );
}

#[test]
fn a_write_to_a_table_named_like_an_expression_is_reported() {
    assert_eq!(names("WITH mine AS (SELECT 1) DELETE FROM mine"), ["mine"]);
    assert_eq!(
        names("INSERT INTO x WITH x AS (SELECT * FROM other) SELECT * FROM x"),
        ["x", "other"]
    );
}

#[test]
fn a_trigger_reports_its_table_and_what_its_body_touches() {
    assert_eq!(
        names("CREATE TRIGGER t AFTER INSERT ON mine BEGIN DELETE FROM other; END"),
        ["mine", "other"]
    );
}
