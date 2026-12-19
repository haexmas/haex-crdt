//! The replicas and the transport between them, in two topologies a
//! consumer builds:
//!
//! - **relay**: each replica uploads only its own changes, newer than its
//!   upload cursor, to a server log; it downloads the other replicas' entries
//!   it has not seen yet, page by page with [`paginate_changes`].
//! - **peer**: a replica hands another one everything it holds, its own
//!   changes and the ones it received, as one batch.

use std::collections::HashSet;

use haex_crdt::{compare_hlc_strings, hlc_is_newer, paginate_changes, ColumnChange};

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
    /// and of every `UNIQUE` clear and merge record a store wrote, recorded
    /// after it applied.
    pub written: HashSet<String>,
    /// Every `UNIQUE` clear a store wrote: the note's row key and the HLC.
    pub cleared: HashSet<(usize, String, String)>,
}

impl World {
    pub fn new(replicas: usize) -> Self {
        World {
            replicas: (0..replicas).map(|_| Replica::open()).collect(),
            log: Vec::new(),
            push_cursor: vec![None; replicas],
            pull_cursor: vec![0; replicas],
            written: HashSet::new(),
            cleared: HashSet::new(),
        }
    }

    /// Records the clears `replica` wrote, also as written HLCs. Ignore NULL
    /// slugs from user writes: their HLCs are already in `written`; a
    /// conflict clear has a fresh HLC when it is first seen. Records the
    /// HLCs of its merge records too.
    fn record_clears(&mut self, replica: usize) {
        for (row, hlc) in self.replicas[replica].clears() {
            if self.written.insert(hlc.clone()) {
                self.cleared.insert((replica, row, hlc));
            }
        }
        self.written.extend(self.replicas[replica].merge_records());
    }

    /// What breaks SC-003 of spec 011 on any replica: a note that still
    /// refers to a contact merged away.
    pub fn references_to_merged_rows(&self) -> Vec<String> {
        let mut broken = Vec::new();
        for (index, replica) in self.replicas.iter().enumerate() {
            for (note, contact) in replica.references_to_merged() {
                broken.push(format!(
                    "replica {index}: note {note} refers to merged contact {contact}"
                ));
            }
        }
        broken
    }

    /// What breaks SC-002 of spec 011 on any replica: a clear whose
    /// displaced value no conflict holds, a displaced value two conflicts
    /// hold, or a replica whose conflicts differ from replica 0's.
    pub fn lost_or_doubled_values(&self) -> Vec<String> {
        let mut broken = Vec::new();
        let first = self.replicas[0].conflicts();
        for (index, replica) in self.replicas.iter().enumerate() {
            let conflicts = replica.conflicts();
            if conflicts != first {
                broken.push(format!(
                    "replica {index} holds other conflicts than replica 0"
                ));
            }
            // (loser row, column, HLC of the displaced value)
            let mut displaced: Vec<(String, String, String)> = Vec::new();
            for [_, _, loser, _, _, _, cells] in &conflicts {
                let cells: serde_json::Map<String, serde_json::Value> =
                    serde_json::from_str(cells).expect("displaced is a JSON object");
                for (column, cell) in cells {
                    let hlc = cell["hlc"].as_str().unwrap_or_default().to_string();
                    displaced.push((loser.clone(), column, hlc));
                }
            }
            let distinct: HashSet<&(String, String, String)> = displaced.iter().collect();
            if distinct.len() != displaced.len() {
                broken.push(format!("replica {index} holds one value in two conflicts"));
            }
            // Match each clear to a distinct displaced claim, newest eligible
            // claim first. One old conflict cannot account for two clears.
            // Each replica may independently clear the same displaced claim,
            // so match distinct claims within that replica's clear history.
            let replica_clears = self
                .cleared
                .iter()
                .filter(|(cleared_by, _, _)| *cleared_by == index)
                .map(|(_, row, clear)| (row.clone(), clear.clone()))
                .collect();
            let missing = missing_clear_conflicts(&replica_clears, &displaced);
            for (row, clear) in missing {
                broken.push(format!(
                    "replica {index} has no conflict for the clear of {row} at {clear}"
                ));
            }
        }
        broken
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
            Step::Restart { replica } => {
                // The open retries held groups, which can clear.
                self.replicas[*replica].restart();
                self.record_clears(*replica);
            }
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
            self.record_clears(replica);
        }
    }

    fn exchange(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        let changes = self.replicas[from].changes(None, false);
        self.replicas[to].apply(changes);
        self.record_clears(to);
    }

    /// Delivers everything to everyone over the relay, in rounds until a
    /// round uploads nothing new. Applying a batch can leave a local write to
    /// upload (a row kept against a delete is queued for resend); a sync that never
    /// goes quiet fails.
    pub fn settle_relay(&mut self) {
        for replica in 0..self.replicas.len() {
            self.replicas[replica].retry_held();
            self.record_clears(replica);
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
        for replica in 0..self.replicas.len() {
            self.replicas[replica].retry_held();
            self.record_clears(replica);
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

/// Finds clears that do not have a distinct, older displaced `slug` claim.
fn missing_clear_conflicts(
    cleared: &HashSet<(String, String)>,
    displaced: &[(String, String, String)],
) -> Vec<(String, String)> {
    let mut clears: Vec<_> = cleared.iter().cloned().collect();
    clears.sort_by(|(_, a), (_, b)| compare_hlc_strings(a, b));
    let mut available = displaced.to_vec();
    let mut missing = Vec::new();
    for (row, clear) in clears {
        let candidate = available
            .iter()
            .enumerate()
            .filter(|(_, (loser, column, claim))| {
                loser == &row && column == "slug" && hlc_is_newer(&clear, claim)
            })
            .max_by(|(_, (_, _, a)), (_, (_, _, b))| compare_hlc_strings(a, b))
            .map(|(index, _)| index);
        if let Some(index) = candidate {
            available.remove(index);
        } else {
            missing.push((row, clear));
        }
    }
    missing
}

#[cfg(test)]
#[path = "world_tests.rs"]
mod tests;
