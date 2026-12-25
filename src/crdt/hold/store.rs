//! Reads and writes the held-groups bookkeeping (data-model.md).
//!
//! One row per held transaction group in [`TABLE_HELD_GROUPS`], and one row
//! per row it writes in [`TABLE_HELD_ROWS`], so an apply call finds the held
//! groups its batch can complete without reading every held group.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::crdt::apply::canonical_row_key;
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::crdt::hlc_order;
use crate::crdt::hold::{HeldGroup, HeldReason};
use crate::crdt::scanner::{group_bytes, ColumnChange};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::table_names::{TABLE_HELD_GROUPS, TABLE_HELD_ROWS};

/// A held group as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredGroup {
    pub id: i64,
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    pub reason: HeldReason,
    pub refetch: bool,
    pub received: bool,
    pub bytes: usize,
    pub changes: Vec<ColumnChange>,
}

/// A group to hold: new, or an update of one held already.
pub(crate) struct NewHeld<'a> {
    pub origin: Uuid,
    pub hlc: &'a str,
    pub scope: Option<&'a str>,
    pub reason: &'a HeldReason,
    pub changes: &'a [ColumnChange],
}

const COLUMNS: &str = "id, origin, hlc, scope, reason, detail, refetch, received, bytes, changes";

fn read_group(row: &rusqlite::Row<'_>) -> rusqlite::Result<(StoredRaw, Vec<u8>)> {
    Ok((
        StoredRaw {
            id: row.get(0)?,
            origin: row.get(1)?,
            hlc: row.get(2)?,
            scope: row.get(3)?,
            reason: row.get(4)?,
            detail: row.get(5)?,
            refetch: row.get::<_, i64>(6)? != 0,
            received: row.get::<_, i64>(7)? != 0,
            bytes: row.get::<_, i64>(8)?,
        },
        row.get(9)?,
    ))
}

struct StoredRaw {
    id: i64,
    origin: String,
    hlc: String,
    scope: Option<String>,
    reason: String,
    detail: Option<String>,
    refetch: bool,
    received: bool,
    bytes: i64,
}

fn corrupt(id: i64, what: &str) -> DatabaseError {
    DatabaseError::ValidationError {
        reason: format!("held group {id} in {TABLE_HELD_GROUPS} has an unreadable {what}"),
    }
}

fn decode((raw, changes): (StoredRaw, Vec<u8>)) -> Result<StoredGroup> {
    let origin = Uuid::parse_str(&raw.origin).map_err(|_| corrupt(raw.id, "origin"))?;
    let reason = HeldReason::from_columns(&raw.reason, raw.detail.as_deref())
        .ok_or_else(|| corrupt(raw.id, "reason"))?;
    let changes: Vec<ColumnChange> =
        serde_json::from_slice(&changes).map_err(|_| corrupt(raw.id, "list of changes"))?;
    Ok(StoredGroup {
        id: raw.id,
        origin,
        hlc: raw.hlc,
        scope: raw.scope,
        reason,
        refetch: raw.refetch,
        received: raw.received,
        bytes: usize::try_from(raw.bytes).unwrap_or(0),
        changes,
    })
}

fn query(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<StoredGroup>> {
    let mut statement = conn.prepare(sql)?;
    let raw = statement
        .query_map(args, read_group)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter().map(decode).collect()
}

/// The held group `(origin, hlc)`, if there is one.
pub(crate) fn find(conn: &Connection, origin: Uuid, hlc: &str) -> Result<Option<StoredGroup>> {
    let sql = format!("SELECT {COLUMNS} FROM {TABLE_HELD_GROUPS} WHERE origin = ?1 AND hlc = ?2");
    Ok(query(conn, &sql, &[&origin.to_string(), &hlc])?
        .into_iter()
        .next())
}

/// The held groups that write any of `rows` (canonical `(table, row_pks)`
/// keys, see [`row_keys`]).
pub(crate) fn by_rows(
    conn: &Connection,
    rows: &BTreeSet<(String, String)>,
) -> Result<Vec<StoredGroup>> {
    let mut ids = BTreeSet::new();
    let mut statement = conn.prepare(&format!(
        "SELECT group_id FROM {TABLE_HELD_ROWS} WHERE table_name = ?1 AND row_pks = ?2"
    ))?;
    for (table, row_pks) in rows {
        let found = statement
            .query_map(params![table, row_pks], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.extend(found);
    }
    by_ids(conn, &ids)
}

fn by_ids(conn: &Connection, ids: &BTreeSet<i64>) -> Result<Vec<StoredGroup>> {
    let sql = format!("SELECT {COLUMNS} FROM {TABLE_HELD_GROUPS} WHERE id = ?1");
    let mut groups = Vec::with_capacity(ids.len());
    for id in ids {
        groups.extend(query(conn, &sql, &[id])?);
    }
    Ok(groups)
}

/// The held groups whose stored reason is one of `reasons` (the names of
/// [`HeldReason::to_columns`]).
pub(crate) fn by_reasons(conn: &Connection, reasons: &[&str]) -> Result<Vec<StoredGroup>> {
    let sql = format!("SELECT {COLUMNS} FROM {TABLE_HELD_GROUPS} WHERE reason = ?1");
    let mut groups = Vec::new();
    for reason in reasons {
        groups.extend(query(conn, &sql, &[reason])?);
    }
    Ok(groups)
}

/// Every held group, ordered by scope and then by HLC.
pub(crate) fn all(conn: &Connection) -> Result<Vec<StoredGroup>> {
    let sql = format!("SELECT {COLUMNS} FROM {TABLE_HELD_GROUPS}");
    let mut groups = query(conn, &sql, &[])?;
    groups.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| hlc_order::compare(&a.hlc, &b.hlc))
    });
    Ok(groups)
}

/// Every held group of the given scopes.
pub(crate) fn in_scopes(conn: &Connection, scopes: &BTreeSet<String>) -> Result<Vec<StoredGroup>> {
    let sql = format!("SELECT {COLUMNS} FROM {TABLE_HELD_GROUPS} WHERE scope = ?1");
    let mut groups = Vec::new();
    for scope in scopes {
        groups.extend(query(conn, &sql, &[scope])?);
    }
    Ok(groups)
}

/// The oldest HLC held from each origin, read without the groups' changes.
pub(crate) fn oldest_per_origin(conn: &Connection) -> Result<BTreeMap<Uuid, String>> {
    let mut statement =
        conn.prepare(&format!("SELECT id, origin, hlc FROM {TABLE_HELD_GROUPS}"))?;
    let rows = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut oldest: BTreeMap<Uuid, String> = BTreeMap::new();
    for (id, origin, hlc) in rows {
        // A row that cannot name its origin would leave that origin uncapped.
        let origin = Uuid::parse_str(&origin).map_err(|_| corrupt(id, "origin"))?;
        match oldest.get(&origin) {
            Some(known) if hlc_order::compare(&hlc, known) != std::cmp::Ordering::Less => {}
            _ => {
                oldest.insert(origin, hlc);
            }
        }
    }
    Ok(oldest)
}

pub(crate) fn hlcs_in_scope(conn: &Connection, scope: &str) -> Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare(&format!(
        "SELECT id, hlc FROM {TABLE_HELD_GROUPS} WHERE scope = ?1"
    ))?;
    let rows = statement
        .query_map([scope], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Removes the held groups of `scope` (`None`: the unscoped ones) whose HLC
/// is at most `up_to`, and returns how many.
pub(crate) fn discard(conn: &Connection, scope: Option<&str>, up_to: &str) -> Result<usize> {
    let mut statement = conn.prepare(&format!(
        "SELECT id, hlc FROM {TABLE_HELD_GROUPS} WHERE scope IS ?1"
    ))?;
    let rows = statement
        .query_map([scope], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut discarded = 0;
    for (id, hlc) in rows {
        if hlc_order::compare(&hlc, up_to) != std::cmp::Ordering::Greater {
            delete(conn, id)?;
            discarded += 1;
        }
    }
    Ok(discarded)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Holds `group`. A group held already under the same `(origin, hlc)` gets
/// the new changes, scope and reason, and loses its refetch mark (a fresh
/// copy replaces it); `refetch` marks it again.
pub(crate) fn put(
    conn: &Connection,
    group: &NewHeld<'_>,
    refetch: bool,
    received: bool,
) -> Result<i64> {
    let (reason, detail) = group.reason.to_columns();
    let changes =
        serde_json::to_vec(group.changes).map_err(|source| DatabaseError::SerializationError {
            context: "held changes".to_string(),
            source,
        })?;
    let bytes = i64::try_from(group_bytes(group.changes)).unwrap_or(i64::MAX);
    let id: i64 = conn.query_row(
        &format!(
            "INSERT INTO {TABLE_HELD_GROUPS} \
                 (origin, hlc, scope, reason, detail, refetch, received, bytes, changes, held_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT (origin, hlc) DO UPDATE SET \
                 scope = excluded.scope, reason = excluded.reason, \
                 detail = excluded.detail, refetch = excluded.refetch, \
                 received = MAX({TABLE_HELD_GROUPS}.received, excluded.received), \
                 bytes = excluded.bytes, changes = excluded.changes \
             RETURNING id"
        ),
        params![
            group.origin.to_string(),
            group.hlc,
            group.scope,
            reason,
            detail,
            i64::from(refetch),
            i64::from(received),
            bytes,
            changes,
            now_ms(),
        ],
        |r| r.get(0),
    )?;
    conn.execute(
        &format!("DELETE FROM {TABLE_HELD_ROWS} WHERE group_id = ?1"),
        [id],
    )?;
    let mut insert = conn.prepare(&format!(
        "INSERT OR IGNORE INTO {TABLE_HELD_ROWS} (group_id, table_name, row_pks) \
         VALUES (?1, ?2, ?3)"
    ))?;
    for (table, row_pks) in row_keys(group.changes) {
        insert.execute(params![id, table, row_pks])?;
    }
    Ok(id)
}

/// Replaces the stored changes of held group `id` with `changes`, which
/// write the same rows (the signature upgrade re-signs them). Its reason,
/// marks and age stay.
pub(crate) fn rewrite_changes(conn: &Connection, id: i64, changes: &[ColumnChange]) -> Result<()> {
    let encoded =
        serde_json::to_vec(changes).map_err(|source| DatabaseError::SerializationError {
            context: "held changes".to_string(),
            source,
        })?;
    let bytes = i64::try_from(group_bytes(changes)).unwrap_or(i64::MAX);
    conn.execute(
        &format!("UPDATE {TABLE_HELD_GROUPS} SET changes = ?1, bytes = ?2 WHERE id = ?3"),
        params![encoded, bytes, id],
    )?;
    Ok(())
}

/// Removes the changes to `columns` (`(table, column)` pairs) from every held
/// group, and a group left without changes. The rest of a group keeps its
/// reason and marks.
pub(crate) fn drop_columns(conn: &Connection, columns: &[(&str, &str)]) -> Result<()> {
    if !any(conn)? {
        return Ok(());
    }
    for mut group in all(conn)? {
        let before = group.changes.len();
        group.changes.retain(|change| {
            !columns.contains(&(change.table_name.as_str(), change.column_name.as_str()))
        });
        if group.changes.is_empty() {
            delete(conn, group.id)?;
        } else if group.changes.len() < before {
            put(
                conn,
                &NewHeld {
                    origin: group.origin,
                    hlc: &group.hlc,
                    scope: group.scope.as_deref(),
                    reason: &group.reason,
                    changes: &group.changes,
                },
                group.refetch,
                group.received,
            )?;
        }
    }
    Ok(())
}

/// Records that a copy arrived while preserving the original held payload.
pub(crate) fn mark_received(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!("UPDATE {TABLE_HELD_GROUPS} SET received = 1 WHERE id = ?1"),
        [id],
    )?;
    Ok(())
}

/// Removes a held group and its rows.
pub(crate) fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        &format!("DELETE FROM {TABLE_HELD_ROWS} WHERE group_id = ?1"),
        [id],
    )?;
    conn.execute(
        &format!("DELETE FROM {TABLE_HELD_GROUPS} WHERE id = ?1"),
        [id],
    )?;
    Ok(())
}

/// The bytes held in `scope` (`None`: the unscoped groups).
pub(crate) fn bytes_in(conn: &Connection, scope: Option<&str>) -> Result<usize> {
    let bytes: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(bytes), 0) FROM {TABLE_HELD_GROUPS} WHERE scope IS ?1"),
        [scope],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(bytes).unwrap_or(0))
}

/// Whether any group is held.
/// Asked on every apply call, so its statement is cached.
pub(crate) fn any(conn: &Connection) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!("SELECT 1 FROM {TABLE_HELD_GROUPS} LIMIT 1"))?
        .query_row([], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Every held group, as [`crate::Database::held_groups`] lists them.
pub(crate) fn list(conn: &Connection) -> Result<Vec<HeldGroup>> {
    Ok(all(conn)?
        .into_iter()
        .map(|group| HeldGroup {
            tables: group
                .changes
                .iter()
                .map(|c| c.table_name.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            origin: group.origin,
            hlc: group.hlc,
            scope: group.scope,
            reason: group.reason,
            bytes: group.bytes,
            refetch: group.refetch,
        })
        .collect())
}

/// The rows `changes` write, as canonical `(table, row_pks)` keys. A
/// delete-log entry names the row it deletes, when its cells carry it.
pub(crate) fn row_keys(changes: &[ColumnChange]) -> BTreeSet<(String, String)> {
    let mut keys = BTreeSet::new();
    for change in changes {
        let key = if change.table_name == DELETED_ROWS_TABLE {
            delete_target(changes, &change.row_pks)
        } else {
            canonical_row_key(&change.table_name, &change.row_pks)
        };
        keys.extend(key);
    }
    keys
}

/// The `(table, row_pks)` a delete-log row of `changes` deletes, read from
/// its `table_name` and `row_pks` cells.
pub(crate) fn delete_target(changes: &[ColumnChange], log_row: &str) -> Option<(String, String)> {
    let cell = |column: &str| {
        changes
            .iter()
            .find(|c| {
                c.table_name == DELETED_ROWS_TABLE
                    && c.row_pks == log_row
                    && c.column_name == column
            })
            .and_then(|c| match &c.value {
                JsonValue::String(s) => Some(s.clone()),
                _ => None,
            })
    };
    canonical_row_key(&cell("table_name")?, &cell("row_pks")?)
}
