//! The hold limits of one call (research R7): a group that would cross its
//! scope's limit is refused, neither applied nor held, and so is every later
//! new group of its origin in the call.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::hlc_order;
use crate::crdt::hold::classify::{Candidate, Held};
use crate::crdt::hold::separate::LeftOut;
use crate::crdt::hold::{store, HeldReason, HoldLimits};
use crate::crdt::scanner::group_bytes;
use crate::error::Result;

/// The bytes held per scope as one call goes, and what it refused.
pub(crate) struct Budget {
    limits: HoldLimits,
    used: HashMap<Option<String>, usize>,
    /// Per origin, the lowest HLC refused in this call.
    floors: BTreeMap<Uuid, String>,
    /// Per scope, the oldest stored group that stays held although this call
    /// refused it: later groups of the scope wait behind it all the same.
    refused_heads: HashMap<String, String>,
    pub refused: Vec<Candidate>,
    /// Groups refused for a change without a valid signature, each with the
    /// index of its first such change. They set no floor (spec 003, R7).
    pub refused_signature: Vec<(Candidate, Option<usize>)>,
    /// Cells of unknown signers left out beside a held group. They hold
    /// progress back like a refused group, but no later group of their origin.
    pub left_out: Vec<LeftOut>,
}

impl Held {
    fn additional_bytes(&self) -> usize {
        if self.candidate.stored.is_some() && !self.received {
            return 0;
        }
        group_bytes(&self.candidate.changes).saturating_sub(self.candidate.stored_bytes)
    }

    /// The bytes a stored group adds to its scope because it came from
    /// another one. They are not measured against the limit, but later
    /// groups are.
    fn moved_bytes(&self) -> usize {
        let candidate = &self.candidate;
        let moved = candidate.stored.is_some()
            && !self.received
            && candidate.stored_scope != candidate.scope;
        if moved {
            group_bytes(&candidate.changes)
        } else {
            0
        }
    }
}

impl Budget {
    pub fn new(limits: HoldLimits) -> Self {
        Self {
            limits,
            used: HashMap::new(),
            floors: BTreeMap::new(),
            refused_heads: HashMap::new(),
            refused: Vec::new(),
            refused_signature: Vec::new(),
            left_out: Vec::new(),
        }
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

    /// `AfterHeld` when an earlier group of the candidate's scope is held,
    /// by this call or as a stored group whose new copy it refused.
    pub fn after_held(&self, candidate: &Candidate, held: &[Held]) -> Option<HeldReason> {
        let scope = candidate.scope.as_deref()?;
        (self.behind_refused_head(candidate)
            || held.iter().any(|h| {
                h.candidate.scope.as_deref() == Some(scope)
                    && hlc_order::compare(&h.candidate.hlc, &candidate.hlc) == Ordering::Less
            }))
        .then_some(HeldReason::AfterHeld)
    }

    /// Whether `candidate` waits behind a stored group whose new copy this
    /// call refused.
    pub fn behind_refused_head(&self, candidate: &Candidate) -> bool {
        candidate
            .scope
            .as_ref()
            .and_then(|scope| self.refused_heads.get(scope))
            .is_some_and(|head| hlc_order::compare(head, &candidate.hlc) == Ordering::Less)
    }

    /// Records that the stored group of `candidate` outlives its refusal.
    fn keep_head(&mut self, candidate: &Candidate) {
        let (Some(_), Some(scope)) = (&candidate.stored, &candidate.stored_scope) else {
            return;
        };
        let lower = self
            .refused_heads
            .get(scope)
            .is_none_or(|head| hlc_order::compare(&candidate.hlc, head) == Ordering::Less);
        if lower {
            self.refused_heads
                .insert(scope.clone(), candidate.hlc.clone());
        }
    }

    /// Holds `held` within its scope's limit, or refuses its group. A group
    /// held already counts once, in the store.
    pub fn hold(&mut self, conn: &Connection, held: Held, into: &mut Vec<Held>) -> Result<()> {
        let bytes = held.additional_bytes();
        if bytes == 0 {
            let moved = held.moved_bytes();
            if moved > 0 {
                let used = self.used_in(conn, &held.candidate.scope)?;
                self.used
                    .insert(held.candidate.scope.clone(), used.saturating_add(moved));
            }
            into.push(held);
            return Ok(());
        }
        let scope = held.candidate.scope.clone();
        let limit = match scope {
            Some(_) => self.limits.per_scope_bytes,
            None => self.limits.unscoped_bytes,
        };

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
        let bytes = held.additional_bytes() + held.moved_bytes();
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
        // Without an incoming change to blame, the stored group itself is
        // invalid and is removed.
        if change.is_some() {
            self.keep_head(&candidate);
        }
        self.refused_signature.push((candidate, change));
    }

    /// Refuses `candidate`, and keeps its origin's lowest refused HLC.
    pub fn refuse(&mut self, candidate: Candidate) {
        self.keep_head(&candidate);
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
            self.release(&h);
            self.refuse(h.candidate);
        }
        for candidate in behind {
            self.refuse(candidate);
        }
    }
}
