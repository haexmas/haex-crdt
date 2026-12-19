//! What the model generates: local writes ([`crate::ops`]), sync steps
//! between replicas, and restarts; plus a plain SQLite store that runs the
//! same writes one after another as the reference.

use haex_crdt::rusqlite::{params_from_iter, Connection};
use proptest::prelude::*;

use crate::ops::{number_contacts, op, Op, BODIES, HASHES, IDS, TAG_IDS, TITLES};
use crate::schema::{values, State, MIGRATIONS, TABLES};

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
    let ops = prop_oneof![4 => proptest::collection::vec(op(), 1..=3), 1 => recreate];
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
    let join = Op::Join {
        note: 0,
        tag: 0,
        label: Some(0),
    };
    let slug = Op::SetSlug {
        id: 0,
        slug: Some(0),
    };
    let attachments = (0..HASHES.len()).map(|hash| Op::Attach {
        owner: 0,
        hash,
        body: Some(hash % BODIES.len()),
    });
    notes
        .chain(tags)
        .chain([join, slug])
        .chain(attachments)
        .collect()
}

pub fn scenario(relay: bool) -> impl Strategy<Value = Scenario> {
    (2usize..=3, any::<bool>()).prop_flat_map(move |(replicas, seeded)| {
        proptest::collection::vec(step(replicas, relay), 1..30).prop_map(move |mut steps| {
            let mut next = 0;
            for step in &mut steps {
                if let Step::Write { ops, .. } = step {
                    number_contacts(ops, &mut next);
                }
            }
            Scenario {
                replicas,
                seeded,
                steps,
            }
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
        State(
            TABLES
                .iter()
                .map(|(table, sql)| {
                    let mut stmt = self.0.prepare(sql).expect("reference select");
                    let rows = stmt
                        .query_map([], values)
                        .expect("reference rows")
                        .collect::<Result<_, _>>()
                        .expect("reference row");
                    (*table, rows)
                })
                .collect(),
        )
    }
}
