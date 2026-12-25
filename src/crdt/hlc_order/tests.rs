use super::*;
use rusqlite::Connection;

const T19: &str = "9999999999999999999";
const T20: &str = "10000000000000000000";
const T_OVER_U64: &str = "99999999999999999999999";

#[test]
fn rust_order_is_numeric_beyond_u64() {
    assert_eq!(
        compare(&format!("{T19}/1"), &format!("{T20}/1")),
        Ordering::Less
    );
    assert_eq!(
        compare(&format!("{T20}/1"), &format!("{T_OVER_U64}/1")),
        Ordering::Less
    );
    assert_eq!(
        compare(&format!("{T_OVER_U64}/1"), &format!("{T_OVER_U64}/2")),
        Ordering::Less,
        "equal time falls through to the node"
    );
}

#[test]
fn node_order_ignores_leading_zeros_and_case_at_any_width() {
    assert_eq!(compare("5/01", "5/1"), Ordering::Equal);
    assert_eq!(compare("5/AB", "5/ab"), Ordering::Equal);
    assert_eq!(compare("5/02", "5/10"), Ordering::Less);
    let wide = "1".to_string() + &"0".repeat(40);
    assert_eq!(compare(&format!("5/{wide}"), "5/ffff"), Ordering::Greater);
}

#[test]
fn malformed_parts_count_as_zero() {
    assert_eq!(compare("", "1/1"), Ordering::Less);
    assert_eq!(compare("abc/1", "1/1"), Ordering::Less);
    assert_eq!(compare("1/zz", "1/1"), Ordering::Less);
    assert_eq!(compare("0/01", "1/1"), Ordering::Less);
    assert_eq!(compare("", "0/0"), Ordering::Equal);
}

fn sql_bool(conn: &Connection, expr: &str, hlc: &str, param: &str) -> bool {
    conn.query_row(
        &format!("SELECT {expr} FROM (SELECT ?1 AS h)"),
        [hlc, param],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn sql_time_order_matches_rust_for_every_pair() {
    let conn = Connection::open_in_memory().unwrap();
    let values = [
        "", "abc", "0/0", "0/01", "1/1", "99/1", "100/1", "7/ab", "7", "007/1", T19, T20,
        T_OVER_U64,
    ];
    let lt = sql_time_lt("h", "?2");
    let ge = sql_time_ge("h", "?2");
    for a in values {
        for b in values {
            let (ta, tb) = (time_key(a), time_key(b));
            let expected = cmp_keys(ta, tb);
            assert_eq!(
                sql_bool(&conn, &lt, a, tb),
                expected == Ordering::Less,
                "lt {a:?} vs {b:?}"
            );
            assert_eq!(
                sql_bool(&conn, &ge, a, tb),
                expected != Ordering::Less,
                "ge {a:?} vs {b:?}"
            );
        }
    }
}

fn sql_first(values: &[&str]) -> String {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE t (h TEXT)").unwrap();
    for h in values {
        conn.execute("INSERT INTO t VALUES (?1)", [h]).unwrap();
    }
    conn.query_row(
        &format!("SELECT h FROM t ORDER BY {} LIMIT 1", sql_order_desc("h")),
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn sql_order_desc_puts_the_widest_time_first() {
    assert_eq!(
        sql_first(&["5/1", T19, T_OVER_U64, T20, "100/1"]),
        T_OVER_U64
    );
}

#[test]
fn sql_order_desc_breaks_a_time_tie_by_node_like_compare() {
    // Inserted in both orders so the result cannot come from row order.
    for values in [
        ["5/9", "5/0A", "5/ff", "5/zz"],
        ["5/zz", "5/ff", "5/0A", "5/9"],
    ] {
        let first = sql_first(&values);
        assert_eq!(first, "5/ff");
        assert!(values.iter().all(|v| compare(&first, v) != Ordering::Less));
    }
}

#[test]
fn u64_time_key_has_no_leading_zeros_and_zero_is_empty() {
    assert_eq!(u64_time_key(0), "");
    assert_eq!(u64_time_key(u64::MAX), "18446744073709551615");
}

#[test]
fn is_node_matches_by_key_and_never_on_malformed_parts() {
    assert!(is_node("5/01", 1));
    assert!(is_node("5/AB", 0xab));
    assert!(is_node("5/0", 0));
    assert!(!is_node("5/1", 2));
    assert!(!is_node("5", 0));
    assert!(!is_node("5/", 0));
    assert!(!is_node("5/zz", 0));
    let wide = "1".to_string() + &"0".repeat(31);
    assert!(is_node(&format!("5/{wide}"), 1u128 << 124));
    assert!(!is_node(&format!("5/1{wide}"), 1u128 << 124));
}

#[test]
fn just_below_lowers_the_time_at_any_width() {
    assert_eq!(just_below("10/ab").as_deref(), Some("9/ab"));
    assert_eq!(just_below("100/ab").as_deref(), Some("99/ab"));
    assert_eq!(just_below("1/ab").as_deref(), Some("0/ab"));
    assert_eq!(
        just_below(&format!("{T_OVER_U64}/1")).as_deref(),
        Some("99999999999999999999998/1")
    );
    assert_eq!(
        just_below("1000000000000000000000000000000/7").as_deref(),
        Some("999999999999999999999999999999/7")
    );
}

#[test]
fn just_below_has_nothing_below_zero_or_malformed_input() {
    assert_eq!(just_below("0/ab"), None);
    assert_eq!(just_below("000/ab"), None);
    assert_eq!(just_below("x/ab"), None);
    assert_eq!(just_below("/ab"), None);
    assert_eq!(just_below("10"), None);
}

#[test]
fn just_below_orders_right_before() {
    for hlc in ["10/ab", "100/ab", &format!("{T_OVER_U64}/1"), "7/0"] {
        let below = just_below(hlc).unwrap();
        assert_eq!(compare(&below, hlc), Ordering::Less, "{below} < {hlc}");
    }
}

#[test]
fn just_above_raises_the_time_at_any_width() {
    assert_eq!(just_above("9/ab").as_deref(), Some("10/ab"));
    assert_eq!(just_above("199/ab").as_deref(), Some("200/ab"));
    assert_eq!(just_above("0/1").as_deref(), Some("1/1"));
    assert_eq!(
        just_above("99999999999999999999998/1"),
        Some(format!("{T_OVER_U64}/1"))
    );
    for malformed in ["x/ab", "/ab", "10"] {
        assert_eq!(just_above(malformed), None);
    }
}

#[test]
fn just_above_undoes_just_below() {
    for hlc in ["10/ab", "100/ab", &format!("{T_OVER_U64}/1"), "7/0"] {
        let above = just_above(hlc).unwrap();
        assert_eq!(compare(hlc, &above), Ordering::Less, "{hlc} < {above}");
        assert_eq!(just_below(&above).as_deref(), Some(hlc));
    }
}
