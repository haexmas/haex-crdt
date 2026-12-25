//! Per-origin sync progress (spec 002, R5).
//!
//! For each origin, the newest HLC this store has received from it: applied,
//! held, or finally skipped. A consumer's transport sends the vector to a
//! peer and gets back what lies beyond it. Progress only rises, and only in
//! the transaction that stored what it covers.
//!
//! A group refused because its hold scope is full sets a **floor** for its
//! origin: progress may not reach it until [`crate::Database::begin_pull`]
//! starts the next pull, which asks the peer from below the floor and so
//! gets the refused group again. The floor then becomes the origin's
//! **pending** bound: it no longer limits progress, but requests and served
//! progress stay below it until [`crate::Database::finish_pull`], so an
//! interrupted pull asks again.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::crdt::hlc_order::{self, just_below};
use crate::crdt::hold::store;
use crate::error::Result;
use crate::table_names::{TABLE_HELD_GROUPS, TABLE_ORIGIN_PROGRESS};

/// Progress per origin: origin → newest HLC received from it. A missing
/// origin means nothing was received from it.
pub type ProgressVector = BTreeMap<Uuid, String>;

#[cfg(test)]
#[path = "progress/tests.rs"]
mod tests;

struct Row {
    hlc: Option<String>,
    floor: Option<String>,
    refused_to: Option<String>,
}

fn row(conn: &Connection, origin: Uuid) -> Result<Option<Row>> {
    // Read and written on every apply call: both statements are cached.
    Ok(conn
        .prepare_cached(&format!(
            "SELECT hlc, floor, refused_to FROM {TABLE_ORIGIN_PROGRESS} WHERE origin = ?1"
        ))?
        .query_row([origin.to_string()], |r| {
            Ok(Row {
                hlc: r.get(0)?,
                floor: r.get(1)?,
                refused_to: r.get(2)?,
            })
        })
        .optional()?)
}

fn newer(candidate: &str, current: Option<&str>) -> bool {
    current.is_none_or(|current| hlc_order::compare(candidate, current) == Ordering::Greater)
}

/// `hlc`, lowered to just below `floor` when it reaches it.
fn capped(hlc: &str, floor: Option<&str>) -> Option<String> {
    match floor {
        Some(floor) if hlc_order::compare(hlc, floor) != Ordering::Less => just_below(floor),
        _ => Some(hlc.to_string()),
    }
}

/// Raises each origin of `updates` to its value, never lowering it and
/// never to or past the origin's floor.
pub(crate) fn advance(conn: &Connection, updates: &ProgressVector) -> Result<()> {
    for (origin, hlc) in updates {
        let current = row(conn, *origin)?;
        let floor = current.as_ref().and_then(|r| r.floor.as_deref());
        let Some(target) = capped(hlc, floor) else {
            continue;
        };
        if !newer(&target, current.as_ref().and_then(|r| r.hlc.as_deref())) {
            continue;
        }
        conn.prepare_cached(&format!(
            "INSERT INTO {TABLE_ORIGIN_PROGRESS} (origin, hlc) VALUES (?1, ?2) \
             ON CONFLICT (origin) DO UPDATE SET hlc = excluded.hlc"
        ))?
        .execute(params![origin.to_string(), target])?;
    }
    Ok(())
}

/// Sets `origin`'s floor to `hlc`, the HLC of a refused group, unless a
/// lower one is set already, and keeps the newest one refused: a pull that
/// ends below it has not brought every refused group back.
pub(crate) fn set_floor(conn: &Connection, origin: Uuid, hlc: &str) -> Result<()> {
    let current = row(conn, origin)?;
    let refused_to = current.as_ref().and_then(|r| r.refused_to.as_deref());
    if newer(hlc, refused_to) {
        conn.execute(
            &format!(
                "INSERT INTO {TABLE_ORIGIN_PROGRESS} (origin, refused_to) VALUES (?1, ?2) \
                 ON CONFLICT (origin) DO UPDATE SET refused_to = excluded.refused_to"
            ),
            params![origin.to_string(), hlc],
        )?;
    }
    let floor = current.as_ref().and_then(|r| r.floor.as_deref());
    if floor.is_some_and(|floor| hlc_order::compare(floor, hlc) != Ordering::Greater) {
        return Ok(());
    }
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_ORIGIN_PROGRESS} (origin, floor) VALUES (?1, ?2) \
             ON CONFLICT (origin) DO UPDATE SET floor = excluded.floor"
        ),
        params![origin.to_string(), hlc],
    )?;
    Ok(())
}

/// The stored progress.
pub(crate) fn read(conn: &Connection) -> Result<ProgressVector> {
    let mut statement = conn.prepare(&format!(
        "SELECT origin, hlc FROM {TABLE_ORIGIN_PROGRESS} WHERE hlc IS NOT NULL"
    ))?;
    let rows = statement
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(origin, hlc)| Some((Uuid::parse_str(&origin).ok()?, hlc)))
        .collect())
}

/// The vector to request at the start of a pull: the stored progress,
/// lowered to just below every open request and every held group marked for
/// a fresh copy. Turns every floor into a pending bound, because a pull
/// from here sends the refused groups again, if it gets that far.
pub(crate) fn begin_pull(conn: &Connection) -> Result<ProgressVector> {
    let mut lower_bounds = open_requests(conn)?;
    for (origin, bound) in &lower_bounds {
        conn.execute(
            &format!(
                "UPDATE {TABLE_ORIGIN_PROGRESS} SET pending = ?2, floor = NULL WHERE origin = ?1"
            ),
            params![origin.to_string(), bound],
        )?;
    }
    lower_to(
        &mut lower_bounds,
        store::all(conn)?
            .into_iter()
            .filter(|g| g.refetch)
            .map(|g| (g.origin, g.hlc)),
    );
    let mut vector = read(conn)?;
    lower_below(&mut vector, lower_bounds);
    conn.execute(&format!("UPDATE {TABLE_HELD_GROUPS} SET received = 0"), [])?;
    Ok(vector)
}

/// The progress to report to a peer this store serves: the stored progress,
/// lowered to just below the oldest group held from each origin and below
/// each origin's open request. A held group is not in the store's tables,
/// nor is a group refused at its scope's limit, so a peer that took the plain
/// progress over would count it as received without having it (spec 008).
pub(crate) fn served(conn: &Connection) -> Result<ProgressVector> {
    let mut vector = read(conn)?;
    let mut bounds = open_requests(conn)?;
    lower_to(&mut bounds, store::oldest_per_origin(conn)?);
    lower_below(&mut vector, bounds);
    Ok(vector)
}

/// The HLC each origin still has to be asked from below: its floor or its
/// pending bound, whichever is lower.
fn open_requests(conn: &Connection) -> Result<BTreeMap<Uuid, String>> {
    let mut requests = bounds_in(conn, "floor")?;
    lower_to(&mut requests, bounds_in(conn, "pending")?);
    Ok(requests)
}

/// The bound `column` holds, for every origin that has one.
fn bounds_in(conn: &Connection, column: &'static str) -> Result<BTreeMap<Uuid, String>> {
    let mut statement = conn.prepare(&format!(
        "SELECT origin, {column} FROM {TABLE_ORIGIN_PROGRESS} WHERE {column} IS NOT NULL"
    ))?;
    let rows = statement
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(origin, hlc)| Some((Uuid::parse_str(&origin).ok()?, hlc)))
        .collect())
}

/// Adds each `(origin, hlc)` to `bounds`, keeping the lower bound per origin.
fn lower_to(bounds: &mut BTreeMap<Uuid, String>, more: impl IntoIterator<Item = (Uuid, String)>) {
    for (origin, hlc) in more {
        bounds
            .entry(origin)
            .and_modify(|bound| {
                if hlc_order::compare(&hlc, bound) == Ordering::Less {
                    *bound = hlc.clone();
                }
            })
            .or_insert(hlc);
    }
}

/// Lowers each origin of `vector` that is at or beyond its bound to just
/// below it. An origin whose bound has nothing below it (time 0) is removed:
/// nothing of it is claimed. Origins `vector` lacks stay absent.
fn lower_below(vector: &mut ProgressVector, bounds: BTreeMap<Uuid, String>) {
    for (origin, bound) in bounds {
        let Some(stored) = vector.get(&origin) else {
            continue;
        };
        if hlc_order::compare(stored, &bound) != Ordering::Less {
            match just_below(&bound) {
                Some(below) => vector.insert(origin, below),
                None => vector.remove(&origin),
            };
        }
    }
}

/// Drops the pending bound of every origin the pull has satisfied: the peer
/// `served` up to the newest refused group, and nothing at or below the bound
/// was refused again. What arrived does not count: it may have come from
/// elsewhere during the pull.
fn close_requests(conn: &Connection, served: &ProgressVector) -> Result<()> {
    for (origin, pending) in bounds_in(conn, "pending")? {
        let Some(Row {
            floor, refused_to, ..
        }) = row(conn, origin)?
        else {
            continue;
        };
        let last = refused_to.as_deref().unwrap_or(&pending);
        let reached = served
            .get(&origin)
            .is_some_and(|hlc| hlc_order::compare(hlc, last) != Ordering::Less);
        let refused_again =
            floor.is_some_and(|floor| hlc_order::compare(&floor, &pending) != Ordering::Greater);
        if reached && !refused_again {
            conn.execute(
                &format!(
                    "UPDATE {TABLE_ORIGIN_PROGRESS} SET pending = NULL, \
                     refused_to = CASE WHEN floor IS NULL THEN NULL ELSE refused_to END \
                     WHERE origin = ?1"
                ),
                [origin.to_string()],
            )?;
        }
    }
    Ok(())
}

/// Ends a pull: raises each origin to what the peer `served`, unless it has
/// a floor, closes the requests it satisfied and drops the held groups marked
/// for a fresh copy that their origin has now passed without bringing one.
pub(crate) fn finish_pull(conn: &Connection, served: &ProgressVector) -> Result<()> {
    advance(conn, served)?;
    close_requests(conn, served)?;
    for group in store::all(conn)?.into_iter().filter(|g| g.refetch) {
        let Some(reached) = served.get(&group.origin) else {
            continue;
        };
        let floored = row(conn, group.origin)?.is_some_and(|r| r.floor.is_some());
        if !floored && hlc_order::compare(reached, &group.hlc) != Ordering::Less {
            if group.received {
                conn.execute(
                    &format!("UPDATE {TABLE_HELD_GROUPS} SET received = 0 WHERE id = ?1"),
                    [group.id],
                )?;
            } else {
                store::delete(conn, group.id)?;
            }
        }
    }
    Ok(())
}

/// Raises the stored progress to `progress`, for a consumer moving its own
/// bookkeeping into the crate.
pub(crate) fn import(conn: &Connection, progress: &ProgressVector) -> Result<()> {
    advance(conn, progress)
}
