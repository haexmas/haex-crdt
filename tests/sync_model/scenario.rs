//! What the model generates: local writes over a few shared row ids, sync
//! steps between replicas, and restarts; plus a plain SQLite store that runs
//! the same writes one after another as the reference.
//!
//! Two tables: `notes` with nullable columns, and `tags`, whose NOT NULL
//! `note_id` references a note with `ON DELETE CASCADE`, so a deleted note
//! takes its tags along locally while a peer applies with foreign keys off.

use haex_crdt::rusqlite::types::Value;
use haex_crdt::rusqlite::{params_from_iter, Connection};
use proptest::prelude::*;

/// The consumer migrations, one statement each.
pub const MIGRATIONS: [(&str, &str); 2] = [
    (
        "0001_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT, n INTEGER);",
    ),
    (
        "0002_tags",
        "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, \
         note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, label TEXT NOT NULL);",
    ),
];
pub const SELECT_NOTES: &str = "SELECT id, title, n FROM notes ORDER BY id";
pub const SELECT_TAGS: &str = "SELECT id, note_id, label FROM tags ORDER BY id";

pub type Row = (String, Option<String>, Option<i64>);
pub type TagRow = (String, String, String);

/// Everything a replica holds, compared across replicas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub notes: Vec<Row>,
    pub tags: Vec<TagRow>,
}

impl State {
    /// Builds the state from the raw rows of [`SELECT_NOTES`] and
    /// [`SELECT_TAGS`], whichever store they were read from.
    pub fn from_rows(
        notes: Vec<(String, Value, Value)>,
        tags: Vec<(String, Value, Value)>,
    ) -> Self {
        let text = |value: Value| match value {
            Value::Text(text) => Some(text),
            Value::Null => None,
            other => panic!("expected TEXT or NULL, got {other:?}"),
        };
        let integer = |value: Value| match value {
            Value::Integer(n) => Some(n),
            Value::Null => None,
            other => panic!("expected INTEGER or NULL, got {other:?}"),
        };
        State {
            notes: notes
                .into_iter()
                .map(|(id, title, n)| (id, text(title), integer(n)))
                .collect(),
            tags: tags
                .into_iter()
                .map(|(id, note, label)| {
                    (
                        id,
                        text(note).expect("note_id is NOT NULL"),
                        text(label).expect("label is NOT NULL"),
                    )
                })
                .collect(),
        }
    }
}

/// Few ids and values, so replicas keep writing the same cells.
const IDS: [&str; 3] = ["r0", "r1", "r2"];
const TITLES: [&str; 3] = ["a", "b", "c"];
const TAG_IDS: [&str; 2] = ["t0", "t1"];
const LABELS: [&str; 2] = ["x", "y"];

#[derive(Debug, Clone)]
pub enum Op {
    /// `INSERT … ON CONFLICT DO NOTHING`: creates the row only if it is absent.
    Insert {
        id: usize,
        title: Option<usize>,
        n: Option<i64>,
    },
    /// `INSERT … ON CONFLICT DO UPDATE SET title`: an upsert of one column.
    Upsert {
        id: usize,
        title: Option<usize>,
    },
    SetTitle {
        id: usize,
        title: Option<usize>,
    },
    SetN {
        id: usize,
        n: Option<i64>,
    },
    Delete {
        id: usize,
    },
    /// Tags note `note` if the note exists here (the foreign key holds
    /// locally) and the tag does not.
    Tag {
        id: usize,
        note: usize,
        label: usize,
    },
    Relabel {
        id: usize,
        label: usize,
    },
    Untag {
        id: usize,
    },
}

fn label(label: &usize) -> Value {
    Value::Text(LABELS[*label].to_string())
}

impl Op {
    pub fn sql(&self) -> (&'static str, Vec<Value>) {
        let id = |id: &usize| Value::Text(IDS[*id].to_string());
        let title =
            |t: &Option<usize>| t.map_or(Value::Null, |t| Value::Text(TITLES[t].to_string()));
        let n = |n: &Option<i64>| n.map_or(Value::Null, Value::Integer);
        let tag = |t: &usize| Value::Text(TAG_IDS[*t].to_string());
        match self {
            Op::Insert {
                id: i,
                title: t,
                n: v,
            } => (
                "INSERT INTO notes (id, title, n) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO NOTHING",
                vec![id(i), title(t), n(v)],
            ),
            Op::Upsert { id: i, title: t } => (
                "INSERT INTO notes (id, title) VALUES (?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET title = excluded.title",
                vec![id(i), title(t)],
            ),
            Op::SetTitle { id: i, title: t } => (
                "UPDATE notes SET title = ?2 WHERE id = ?1",
                vec![id(i), title(t)],
            ),
            Op::SetN { id: i, n: v } => {
                ("UPDATE notes SET n = ?2 WHERE id = ?1", vec![id(i), n(v)])
            }
            Op::Delete { id: i } => ("DELETE FROM notes WHERE id = ?1", vec![id(i)]),
            Op::Tag { id: t, note, label } => (
                "INSERT INTO tags (id, note_id, label) SELECT ?1, ?2, ?3 \
                 WHERE EXISTS (SELECT 1 FROM notes WHERE id = ?2) ON CONFLICT(id) DO NOTHING",
                vec![tag(t), id(note), self::label(label)],
            ),
            Op::Relabel { id: t, label } => (
                "UPDATE tags SET label = ?2 WHERE id = ?1",
                vec![tag(t), self::label(label)],
            ),
            Op::Untag { id: t } => ("DELETE FROM tags WHERE id = ?1", vec![tag(t)]),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Step {
    /// One local transaction on `replica`.
    Write {
        replica: usize,
        ops: Vec<Op>,
    },
    /// Relay topology: `replica` uploads its own changes since its cursor.
    Push {
        replica: usize,
    },
    /// Relay topology: `replica` downloads what others uploaded since its
    /// cursor, in pages of at most `page_budget` serialized bytes.
    Pull {
        replica: usize,
        page_budget: usize,
    },
    /// Peer topology: `to` applies everything `from` holds.
    Exchange {
        from: usize,
        to: usize,
    },
    /// Relay topology: `replica` downloads the whole log again, as after a
    /// lost acknowledgement.
    Replay {
        replica: usize,
    },
    Restart {
        replica: usize,
    },
}

fn op(n_ids: usize) -> impl Strategy<Value = Op> {
    let id = 0..n_ids;
    let title = proptest::option::of(0..TITLES.len());
    let n = proptest::option::of(0i64..3);
    prop_oneof![
        3 => (id.clone(), title.clone(), n.clone()).prop_map(|(id, title, n)| Op::Insert { id, title, n }),
        1 => (id.clone(), title.clone()).prop_map(|(id, title)| Op::Upsert { id, title }),
        3 => (id.clone(), title).prop_map(|(id, title)| Op::SetTitle { id, title }),
        2 => (id.clone(), n).prop_map(|(id, n)| Op::SetN { id, n }),
        2 => id.clone().prop_map(|id| Op::Delete { id }),
        2 => (0..TAG_IDS.len(), id, 0..LABELS.len()).prop_map(|(id, note, label)| Op::Tag { id, note, label }),
        2 => (0..TAG_IDS.len(), 0..LABELS.len()).prop_map(|(id, label)| Op::Relabel { id, label }),
        1 => (0..TAG_IDS.len()).prop_map(|id| Op::Untag { id }),
    ]
}

/// A step for `replicas` replicas; `relay` picks push/pull over exchange.
fn step(replicas: usize, relay: bool) -> impl Strategy<Value = Step> {
    let r = 0..replicas;
    // A row deleted and inserted again in one transaction is the crate's
    // replacement for `INSERT OR REPLACE`, which it refuses.
    let recreate = (
        0..IDS.len(),
        proptest::option::of(0..TITLES.len()),
        proptest::option::of(0i64..3),
    )
        .prop_map(|(id, title, n)| vec![Op::Delete { id }, Op::Insert { id, title, n }]);
    let ops = prop_oneof![4 => proptest::collection::vec(op(IDS.len()), 1..=3), 1 => recreate];
    let write = (r.clone(), ops).prop_map(|(replica, ops)| Step::Write { replica, ops });
    let restart = r.clone().prop_map(|replica| Step::Restart { replica });
    if relay {
        prop_oneof![
            6 => write,
            3 => r.clone().prop_map(|replica| Step::Push { replica }),
            3 => (r.clone(), 1usize..1500).prop_map(|(replica, page_budget)| Step::Pull { replica, page_budget }),
            1 => r.prop_map(|replica| Step::Replay { replica }),
            1 => restart,
        ]
        .boxed()
    } else {
        prop_oneof![
            6 => write,
            4 => (r.clone(), r).prop_map(|(from, to)| Step::Exchange { from, to }),
            1 => restart,
        ]
        .boxed()
    }
}

#[derive(Debug, Clone)]
pub struct Scenario {
    pub replicas: usize,
    /// Whether every replica starts from the same fully populated rows, so
    /// the steps edit and delete shared rows rather than mostly creating them.
    pub seeded: bool,
    pub steps: Vec<Step>,
}

/// The write that gives every replica the same starting rows.
pub fn seed() -> Vec<Op> {
    let notes = (0..IDS.len()).map(|id| Op::Insert {
        id,
        title: Some(id),
        n: Some(id as i64),
    });
    let tags = (0..TAG_IDS.len()).map(|id| Op::Tag {
        id,
        note: id,
        label: 0,
    });
    notes.chain(tags).collect()
}

pub fn scenario(relay: bool) -> impl Strategy<Value = Scenario> {
    (2usize..=3, any::<bool>()).prop_flat_map(move |(replicas, seeded)| {
        proptest::collection::vec(step(replicas, relay), 1..30).prop_map(move |steps| Scenario {
            replicas,
            seeded,
            steps,
        })
    })
}

/// A plain SQLite store running the same writes in order: what every
/// replica must hold when no two writes were concurrent.
pub struct Reference(Connection);

impl Reference {
    pub fn new() -> Self {
        let conn = Connection::open_in_memory().expect("reference store");
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .expect("reference foreign keys");
        for (_, sql) in MIGRATIONS {
            conn.execute_batch(sql).expect("reference schema");
        }
        Reference(conn)
    }

    pub fn write(&self, ops: &[Op]) {
        for op in ops {
            let (sql, params) = op.sql();
            self.0
                .execute(sql, params_from_iter(params))
                .expect("reference write");
        }
    }

    pub fn state(&self) -> State {
        let select = |sql: &str| -> Vec<(String, Value, Value)> {
            let mut stmt = self.0.prepare(sql).expect("reference select");
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .expect("reference rows")
                .collect::<Result<_, _>>()
                .expect("reference row")
        };
        State::from_rows(select(SELECT_NOTES), select(SELECT_TAGS))
    }
}
