//! The replicas and the transport between them, in two topologies a
//! consumer builds:
//!
//! - **relay**: each replica uploads only its own changes, newer than its
//!   upload cursor, to a server log; it downloads the other replicas' entries
//!   it has not seen yet, page by page with [`paginate_changes`].
//! - **peer**: a replica hands another one everything it holds, its own
//!   changes and the ones it received, as one batch.

use std::collections::HashSet;

use haex_crdt::{compare_hlc_strings, paginate_changes, ColumnChange};

use crate::replica::Replica;
use crate::scenario::Step;
use crate::schema::State;

/// Rounds a settle may take before the sync counts as never going quiet.
const MAX_SETTLE_ROUNDS: usize = 6;

pub struct World {
    pub replicas: Vec<Replica>,
    /// The relay's log: each entry with the replica that uploaded it.
    log: Vec<(usize, ColumnChange)>,
    push_cursor: Vec<Option<String>>,
    pull_cursor: Vec<usize>,
    /// The HLC of every value a local write made, recorded after each write,
    /// and of every `UNIQUE` clear a store wrote, recorded after it applied.
    pub written: HashSet<String>,
}

impl World {
    pub fn new(replicas: usize) -> Self {
        World {
            replicas: (0..replicas).map(|_| Replica::open()).collect(),
            log: Vec::new(),
            push_cursor: vec![None; replicas],
            pull_cursor: vec![0; replicas],
            written: HashSet::new(),
        }
    }

    pub fn run(&mut self, step: &Step) {
        match step {
            Step::Write { replica, ops } => {
                self.replicas[*replica].write(ops);
                let own = self.replicas[*replica].changes(None, true);
                self.written.extend(
                    own.into_iter()
                        .filter(|c| c.delivered_at.is_none())
                        .map(|c| c.hlc_timestamp),
                );
            }
            Step::Push { replica } => self.push(*replica),
            Step::Pull {
                replica,
                page_budget,
            } => self.pull(*replica, *page_budget),
            Step::Exchange { from, to } => self.exchange(*from, *to),
            Step::Replay { replica } => {
                self.pull_cursor[*replica] = 0;
                self.pull(*replica, usize::MAX);
            }
            Step::Restart { replica } => self.replicas[*replica].restart(),
        }
    }

    fn push(&mut self, replica: usize) {
        let changes = self.replicas[replica].changes(self.push_cursor[replica].as_deref(), true);
        if let Some(newest) = changes
            .iter()
            .map(ColumnChange::delivery_hlc)
            .max_by(|x, y| compare_hlc_strings(x, y))
        {
            self.push_cursor[replica] = Some(newest.to_string());
        }
        self.log
            .extend(changes.into_iter().map(|change| (replica, change)));
    }

    fn pull(&mut self, replica: usize, page_budget: usize) {
        let mut pending: Vec<ColumnChange> = self.log[self.pull_cursor[replica]..]
            .iter()
            .filter(|(uploader, _)| *uploader != replica)
            .map(|(_, change)| change.clone())
            .collect();
        self.pull_cursor[replica] = self.log.len();
        while !pending.is_empty() {
            let (page, _) = paginate_changes(pending.clone(), page_budget);
            assert!(!page.is_empty(), "pagination must make progress");
            let sent: HashSet<&str> = page.iter().map(ColumnChange::delivery_hlc).collect();
            pending.retain(|change| !sent.contains(change.delivery_hlc()));
            self.replicas[replica].apply(page);
            self.written.extend(self.replicas[replica].clears());
        }
    }

    fn exchange(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        let changes = self.replicas[from].changes(None, false);
        self.replicas[to].apply(changes);
        self.written.extend(self.replicas[to].clears());
    }

    /// Delivers everything to everyone over the relay, in rounds until a
    /// round uploads nothing new. Applying a batch can leave a local write to
    /// upload (a row kept against a delete is queued for resend); a sync that never
    /// goes quiet fails.
    pub fn settle_relay(&mut self) {
        for replica in &self.replicas {
            replica.retry_held();
            self.written.extend(replica.clears());
        }
        for _ in 0..MAX_SETTLE_ROUNDS {
            let before = self.log.len();
            for replica in 0..self.replicas.len() {
                self.push(replica);
            }
            if self.log.len() == before && self.all_pulled() {
                return;
            }
            for replica in 0..self.replicas.len() {
                self.pull(replica, usize::MAX);
            }
        }
        panic!("the relay did not go quiet within {MAX_SETTLE_ROUNDS} rounds");
    }

    fn all_pulled(&self) -> bool {
        self.pull_cursor
            .iter()
            .all(|cursor| *cursor == self.log.len())
    }

    /// Delivers everything to everyone peer to peer, in all-pairs rounds
    /// until a round changes no replica's rows or offered changes.
    pub fn settle_peers(&mut self) {
        for replica in &self.replicas {
            replica.retry_held();
            self.written.extend(replica.clears());
        }
        let mut last = self.snapshot();
        for _ in 0..MAX_SETTLE_ROUNDS {
            for from in 0..self.replicas.len() {
                for to in 0..self.replicas.len() {
                    self.exchange(from, to);
                }
            }
            let now = self.snapshot();
            if now == last {
                return;
            }
            last = now;
        }
        panic!("the peers did not go quiet within {MAX_SETTLE_ROUNDS} rounds");
    }

    /// Every replica's rows and the HLCs of every change it offers.
    fn snapshot(&self) -> Vec<(State, Vec<String>)> {
        self.replicas
            .iter()
            .map(|replica| {
                let mut hlcs: Vec<String> = replica
                    .changes(None, false)
                    .into_iter()
                    .map(|change| {
                        format!(
                            "{}|{}|{}",
                            change.row_pks, change.column_name, change.hlc_timestamp
                        )
                    })
                    .collect();
                hlcs.sort();
                (replica.state(), hlcs)
            })
            .collect()
    }
}
