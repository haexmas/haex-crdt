//! Packing changes into pages for transport ([`paginate_changes`]).

use std::collections::HashMap;

use serde::Serialize;

use super::ColumnChange;

/// A change record [`paginate_changes`] can pack into pages: it exposes the
/// HLC identifying the source transaction the change belongs to.
///
/// Pagination needs nothing else from a change record, so the trait keeps
/// the algorithm's invariants — the ≥1 rule, never splitting a
/// transaction-HLC group, ascending HLC order, and with it the HLC-only
/// cursor — in one place. [`ColumnChange`] implements it; a consumer whose
/// change type carries more than the crate's (a decoded signature, a
/// routing key, …) implements it too instead of re-deriving those
/// invariants.
///
/// [`Serialize`] is a supertrait because the packing rule measures the
/// serialized size of each transaction group.
pub trait Paginable: Serialize {
    /// HLC of the transaction that produced this change.
    fn transaction_hlc(&self) -> &str;
}

/// A change is paged by its delivery HLC: a resend travels as one
/// delivery of the store that ships it, whatever its own HLCs are.
impl Paginable for ColumnChange {
    fn transaction_hlc(&self) -> &str {
        self.delivery_hlc()
    }
}

/// Packs whole transaction-HLC groups into pages that fit `page_budget`
/// bytes, returning `(page, has_more)`. Pure and deterministic — no I/O.
///
/// HLC equals one source transaction, so all changes sharing a
/// [`Paginable::transaction_hlc`] belong to one transaction and are never
/// split across a page boundary. For a [`ColumnChange`] that is its
/// delivery HLC, so a resend travels as one delivery. Groups are emitted in ascending HLC order (matching the
/// scanner's global ordering), so a client can resume the next page at
/// the max HLC of the page just received — the cursor stays HLC-only.
///
/// **≥1 rule**: if the page is still empty when the first group alone
/// exceeds the budget, that group is included anyway (with `has_more =
/// true` if later groups exist) — otherwise an at-or-over-budget
/// transaction could never traverse the wire. A group's serialized size is
/// therefore unbounded, and [`MAX_CRDT_TRANSACTION_BYTES`](crate::MAX_CRDT_TRANSACTION_BYTES) does not bound
/// it even for [`ColumnChange`]: that cap counts one write's serialized
/// parameters while each change record re-serializes its table name, PK
/// JSON, column name, HLC, device id and sig, and it is checked on the
/// `Database::write` path only — a transaction applied by
/// `apply_remote_changes` or written straight through a raw connection
/// never passes it. For a consumer's own [`Paginable`] type, whose
/// `Serialize` impl the crate has never seen, there is nothing to relate a
/// group's size to at all. The ≥1 rule is what keeps pagination making
/// progress in every one of those cases.
///
/// Generic over [`Paginable`] so a consumer's own change type gets the same
/// invariants rather than a re-derived copy of them.
pub fn paginate_changes<T: Paginable>(changes: Vec<T>, page_budget: usize) -> (Vec<T>, bool) {
    if changes.is_empty() {
        return (Vec::new(), false);
    }

    let mut groups: HashMap<(String, String), (String, Vec<T>)> = HashMap::new();
    for change in changes {
        let group_hlc = change.transaction_hlc().to_string();
        let key = (
            crate::crdt::hlc_order::time_key(&group_hlc).to_string(),
            crate::crdt::hlc_order::node_key(&group_hlc).to_ascii_lowercase(),
        );
        groups
            .entry(key)
            .or_insert_with(|| (group_hlc, Vec::new()))
            .1
            .push(change);
    }
    let mut ordered: Vec<(String, Vec<T>)> = groups.into_values().collect();
    ordered.sort_by(|a, b| crate::crdt::hlc::compare_hlc_strings(&a.0, &b.0));

    let mut page: Vec<T> = Vec::new();
    let mut running: usize = 0;
    let mut has_more = false;

    for (idx, (_hlc, group)) in ordered.into_iter().enumerate() {
        let group_size = group_bytes(&group);
        let fits = running.saturating_add(group_size) <= page_budget;
        if fits || idx == 0 {
            running = running.saturating_add(group_size);
            page.extend(group);
        } else {
            has_more = true;
            break;
        }
    }

    (page, has_more)
}

/// The serialized size of one transaction group, the measure pages and hold
/// limits use. A group that fails to serialize counts as `usize::MAX`.
pub(crate) fn group_bytes<T: Serialize>(group: &[T]) -> usize {
    serde_json::to_vec(group)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
}
