//! The hold limits of one call (research R7): a group that would cross its
//! scope's limit is refused, neither applied nor held, and so is every later
//! new group of its origin in the call.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::hlc_order;
use crate::crdt::hold::classify::{Candidate, Held};
use crate::crdt::hold::{store, HoldLimits};
use crate::crdt::scanner::group_bytes;
use crate::error::Result;

/// The bytes held per scope as one call goes, and what it refused.
pub(crate) struct Budget {
    limits: HoldLimits,
    used: HashMap<Option<String>, usize>,
    /// Per origin, the lowest HLC refused in this call.
    floors: BTreeMap<Uuid, String>,
    pub refused: Vec<Candidate>,
    /// Groups refused for a change without a valid signature, each with the
    /// index of its first such change. They set no floor (spec 003, R7).
    pub refused_signature: Vec<(Candidate, Option<usize>)>,
}

impl Budget {
    pub fn new(limits: HoldLimits) -> Self {
        Self {
            limits,
            used: HashMap::new(),
            floors: BTreeMap::new(),
            refused: Vec::new(),
            refused_signature: Vec::new(),
        }
    }

    /// The origins this call refused groups of, each with its lowest
    /// refused HLC: progress stops below it (R5).
    pub fn floors(&self) -> &BTreeMap<Uuid, String> {
        &self.floors
    }

    /// Whether `candidate` is a new group of an origin refused at a lower
    /// HLC in this call. A group held already is not new.
    pub fn behind_refused(&self, candidate: &Candidate) -> bool {
        candidate.stored.is_none()
            && candidate.in_batch
            && self
                .floors
                .get(&candidate.origin)
                .is_some_and(|floor| hlc_order::compare(floor, &candidate.hlc) == Ordering::Less)
    }

    /// Holds `held` within its scope's limit, or refuses its group. A group
    /// held already counts once, in the store.
    pub fn hold(&mut self, conn: &Connection, held: Held, into: &mut Vec<Held>) -> Result<()> {
        if held.candidate.stored.is_some() {
            into.push(held);
            return Ok(());
        }
        let scope = held.candidate.scope.clone();
        let limit = match scope {
            Some(_) => self.limits.per_scope_bytes,
            None => self.limits.unscoped_bytes,
        };
        let bytes = group_bytes(&held.candidate.changes);
        let used = self.used_in(conn, &scope)?;
        if used.saturating_add(bytes) > limit {
            self.refuse(held.candidate);
        } else {
            *self.used.entry(scope).or_default() += bytes;
            into.push(held);
        }
        Ok(())
    }

    /// Gives back the bytes `held` took, when the call no longer holds it.
    pub fn release(&mut self, held: &Held) {
        if held.candidate.stored.is_some() {
            return;
        }
        let bytes = group_bytes(&held.candidate.changes);
        if let Some(used) = self.used.get_mut(&held.candidate.scope) {
            *used = used.saturating_sub(bytes);
        }
    }

    fn used_in(&mut self, conn: &Connection, scope: &Option<String>) -> Result<usize> {
        if let Some(used) = self.used.get(scope) {
            return Ok(*used);
        }
        let used = store::bytes_in(conn, scope.as_deref())?;
        self.used.insert(scope.clone(), used);
        Ok(used)
    }

    /// Refuses `candidate` for its change `change`, which has no valid
    /// signature. Progress passes it: nothing will make it valid, so asking
    /// for it again would stall the origin for good.
    pub fn refuse_signature(&mut self, candidate: Candidate, change: Option<usize>) {
        self.refused_signature.push((candidate, change));
    }

    /// Refuses `candidate`, and keeps its origin's lowest refused HLC.
    pub fn refuse(&mut self, candidate: Candidate) {
        let lower = self
            .floors
            .get(&candidate.origin)
            .is_none_or(|floor| hlc_order::compare(&candidate.hlc, floor) == Ordering::Less);
        if lower {
            self.floors.insert(candidate.origin, candidate.hlc.clone());
        }
        self.refused.push(candidate);
    }

    /// Refuses the new groups of `ready` and `held` that a refusal put
    /// behind: a refusal in the write attempt can come after later groups
    /// of its origin were classified.
    pub fn enforce(&mut self, ready: &mut Vec<Candidate>, held: &mut Vec<Held>) {
        let (behind, kept): (Vec<_>, Vec<_>) = std::mem::take(ready)
            .into_iter()
            .partition(|c| self.behind_refused(c));
        *ready = kept;
        let (held_behind, held_kept): (Vec<_>, Vec<_>) = std::mem::take(held)
            .into_iter()
            .partition(|h| self.behind_refused(&h.candidate));
        *held = held_kept;
        for h in held_behind {
            let bytes = group_bytes(&h.candidate.changes);
            if let Some(used) = self.used.get_mut(&h.candidate.scope) {
                *used = used.saturating_sub(bytes);
            }
            self.refuse(h.candidate);
        }
        for candidate in behind {
            self.refuse(candidate);
        }
    }
}
