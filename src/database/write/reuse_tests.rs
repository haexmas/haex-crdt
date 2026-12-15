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
