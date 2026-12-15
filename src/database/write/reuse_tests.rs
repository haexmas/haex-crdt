use super::*;
use crate::database::CrdtTransaction;

impl CrdtTransaction<'_> {
    /// How many statement texts the transaction keeps for reuse.
    pub(crate) fn reused_statements(&self) -> usize {
        self.reuse.entries.len()
    }
}

fn write(sql: &str) -> Reused {
    Reused {
        sql: sql.to_string(),
        charges: true,
    }
}

#[test]
fn a_kept_statement_is_found_by_its_exact_text() {
    let mut table = ReuseTable::default();
    table.insert(
        "SELECT 1",
        Reused {
            sql: "SELECT 1".to_string(),
            charges: false,
        },
    );
    table.insert("INSERT INTO t VALUES (?1)", write("INSERT … rewritten"));

    let select = table.get("SELECT 1").expect("kept");
    assert_eq!(select.sql, "SELECT 1");
    assert!(!select.charges);
    let insert = table.get("INSERT INTO t VALUES (?1)").expect("kept");
    assert_eq!(insert.sql, "INSERT … rewritten");
    assert!(insert.charges);
    assert!(table.get("INSERT INTO t VALUES (?1) ").is_none());
    assert!(table.get("insert into t values (?1)").is_none());
}

#[test]
fn clear_forgets_every_statement() {
    let mut table = ReuseTable::default();
    table.insert("DELETE FROM t", write("DELETE FROM t"));
    assert_eq!(table.entries.len(), 1);
    table.clear();
    assert!(table.entries.is_empty());
    assert!(table.get("DELETE FROM t").is_none());
}

#[test]
fn a_full_table_keeps_no_further_statement() {
    let mut table = ReuseTable::default();
    let long = "x".repeat(MAX_KEPT_BYTES / 4);
    table.insert(&format!("1{long}"), write(&long));
    table.insert(&format!("2{long}"), write(&long));
    assert_eq!(table.entries.len(), 1, "the second does not fit");
    table.insert("SELECT 1", write("SELECT 1"));
    assert!(table.get("SELECT 1").is_some(), "a short one still fits");
    assert!(table.bytes <= MAX_KEPT_BYTES);
    table.clear();
    assert_eq!(table.bytes, 0);
    table.insert(&format!("2{long}"), write(&long));
    assert_eq!(table.entries.len(), 1, "fits again after clear");
}

#[test]
fn keeping_a_text_again_counts_it_once() {
    let mut table = ReuseTable::default();
    table.insert("DELETE FROM t", write("DELETE FROM t"));
    table.insert("DELETE FROM t", write("DELETE FROM t"));
    assert_eq!(table.bytes, 2 * "DELETE FROM t".len());
}
