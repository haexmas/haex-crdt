//! Hybrid Logical Clock service. Owns a logical replica's in-memory HLC,
//! persists the latest timestamp in `haex_crdt_configs_no_sync`, and exposes
//! helpers used by the scanner and apply pipeline.
//!
//! The HLC node UUID is supplied verbatim by the caller (in production, the
//! consumer's [`crate::DatabaseBootstrap`] hook resolves it before
//! `Database::open` calls into this module). The HLC service itself does
//! not fetch or validate the UUID — one open, one UUID.

use crate::table_names::TABLE_CRDT_CONFIGS;
use rusqlite::{params, Connection, Transaction};
use std::{
    fmt::Debug,
    str::FromStr,
    sync::{Arc, Mutex},
    time::Duration,
};
use thiserror::Error;
use uhlc::{system_time_clock, HLCBuilder, Timestamp, HLC, ID, NTP64};
use uuid::Uuid;

const HLC_TIMESTAMP_TYPE: &str = "hlc_timestamp";

/// How far ahead of local now an incoming remote HLC timestamp may lie and
/// still be treated as a clock reading: within this, the timestamp is stored
/// *and* the local clock is advanced past it; beyond it, the change is
/// refused (see `apply_remote_changes`).
///
/// **One-sided.** `uhlc` only rejects drift into the *future*
/// (`msg_time > now && msg_time - now > delta`), so a timestamp in the past
/// is always accepted — it simply loses last-write-wins. This bound is
/// therefore a ceiling on how far a peer may push our clock forward, not a
/// window around now.
///
/// **12 hours, not `uhlc`'s 500 ms default.** Peers are other people's
/// devices: a laptop resuming from sleep, a phone that spent a day offline,
/// a VM with no NTP. At half a second of tolerance those honest devices fall
/// out of tolerance routinely, and the cost of a false refusal is not one
/// lost write but a peer that cannot sync at all. 12 h swallows ordinary
/// device skew (including a whole-timezone misconfiguration) while still
/// bounding how far a hostile or broken peer can drag this device's clock —
/// and thus its own future writes' LWW position — forward.
///
/// **Set explicitly at every construction site**, which deliberately makes
/// `uhlc`'s `UHLC_MAX_DELTA_MS` environment variable inert: sync tolerance
/// is a property of the protocol, not of whoever launched the process.
pub const MAX_REMOTE_HLC_DRIFT: Duration = Duration::from_secs(12 * 60 * 60);

/// The crate's **only** `uhlc::HLC` construction site.
///
/// Every constructor — production and test — funnels through here so that
/// [`MAX_REMOTE_HLC_DRIFT`] cannot be set to a second value by omission:
/// before this existed, `new_with_uuid` inherited `uhlc`'s 500 ms default
/// while `try_initialize` set one second, so a device's drift tolerance
/// depended on which constructor its consumer happened to call.
///
/// `None` yields `HLCBuilder`'s random `ID::rand()`, which is the fallback
/// for a device UUID `uhlc::ID` will not accept (it rejects all-zero ids).
fn build_hlc(node_id: Option<ID>) -> HLC {
    let builder = HLCBuilder::new().with_max_delta(MAX_REMOTE_HLC_DRIFT);
    match node_id {
        Some(id) => builder.with_id(id),
        None => builder,
    }
    .build()
}

/// Ticks of an [`HLC`] left free after every timestamp it issues, about a
/// quarter of a microsecond. A migration puts its result right after the value
/// it replaces, under the same node (see [`crate::crdt::migration_clock`]);
/// while the wall clock lags behind the HLC, the node's next write would
/// otherwise get that very timestamp. A cell would have to change in more
/// than this many statements of migrations between two writes to pass them.
const RESERVED_TICKS: u64 = 1024;

/// The only way to draw a timestamp from `hlc`.
fn draw(hlc: &HLC) -> Timestamp {
    let timestamp = hlc.new_timestamp();
    reserve_after(hlc, &timestamp);
    timestamp
}

/// Moves `hlc` past the ticks reserved after `timestamp`, which it has issued
/// or observed. `uhlc` refuses to do that in one step when the wall clock was
/// set back further than [`MAX_REMOTE_HLC_DRIFT`] while the store is open.
/// Every timestamp drawn then moves the HLC by one tick, so the reserved ones
/// are used up.
fn reserve_after(hlc: &HLC, timestamp: &Timestamp) {
    let end = timestamp.get_time().as_u64().saturating_add(RESERVED_TICKS);
    let end = Timestamp::new(NTP64(end), *timestamp.get_id());
    if hlc.update_with_timestamp(&end).is_err() {
        for _ in 0..RESERVED_TICKS {
            hlc.new_timestamp();
        }
    }
}

/// How far `hlc` lies beyond local now, or `None` if it does not lie beyond
/// it at all (including for a `hlc` that is not a well-formed timestamp).
///
/// Read this against [`MAX_REMOTE_HLC_DRIFT`] to decide whether a remote
/// timestamp is a clock reading. It measures against the same physical clock
/// and applies the same logical-counter masking that
/// `uhlc::HLC::update_with_timestamp` does internally, so a timestamp this
/// function reports as within tolerance is one `update_with_timestamp` will
/// also accept — unless the wall clock runs backwards in between. That
/// equivalence is what lets `apply_remote_changes` refuse over-drift input
/// *before* it opens its transaction and still be sure the clock advance it
/// performs after committing cannot fail for drift.
///
/// A malformed `hlc` returns `None` rather than an error: drift is undefined
/// for a string that is not a timestamp. The apply preflight validates
/// complete `<time>/<node>` timestamps separately; strings without that full
/// shape still reach [`compare_hlc_strings`], which reads them as ancient so
/// they lose LWW instead of being applied.
pub fn remote_hlc_drift(hlc: &str) -> Option<Duration> {
    let remote = *Timestamp::from_str(hlc).ok()?.get_time();
    // uhlc masks off the logical-counter bits of its physical reading before
    // comparing; mask identically so the two comparisons cannot disagree at
    // the boundary by the counter's worth of nanoseconds.
    let mut now = system_time_clock();
    now.0 &= !((1u64 << uhlc::CSIZE) - 1);
    if remote > now {
        Some((remote - now).to_duration())
    } else {
        None
    }
}

#[derive(Error, Debug)]
pub enum HlcError {
    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("Failed to parse persisted HLC timestamp: {0}")]
    ParseTimestamp(String),
    #[error("Failed to parse persisted HLC state: {0}")]
    Parse(String),
    #[error("Failed to parse HLC Node ID: {0}")]
    ParseNodeId(String),
    /// A remote timestamp lay outside `uhlc`'s drift tolerance, so the local
    /// clock was NOT advanced past it. Distinct from [`Self::Parse`] because
    /// the timestamp was well-formed — the two clocks disagree — and the
    /// fix is a clock-skew investigation, not a parser one.
    #[error("Remote HLC '{hlc}' is outside the local clock's drift tolerance: {reason}")]
    RemoteTimestampOutOfTolerance { hlc: String, reason: String },
    /// The latest timestamp this database issued or accepted lies further
    /// beyond the local clock than [`MAX_REMOTE_HLC_DRIFT`], so the HLC
    /// cannot resume from it, and starting below it would hand out
    /// timestamps older than ones already used. The system clock is almost
    /// certainly behind (set back, or reset); the fix is the clock, not the
    /// stored value.
    #[error(
        "the stored HLC '{persisted}' lies more than the drift tolerance ahead of the local clock; check the system clock: {reason}"
    )]
    PersistedTimestampAhead { persisted: String, reason: String },
    #[error("HLC mutex was poisoned")]
    MutexPoisoned,
    #[error("Failed to create node ID: {0}")]
    CreateNodeId(#[from] uhlc::SizeError),
    #[error("No database connection available")]
    NoConnection,
    #[error("HLC service not initialized")]
    NotInitialized,
    #[error("Hex decode error: {0}")]
    HexDecode(String),
    #[error("UTF-8 conversion error: {0}")]
    Utf8Error(String),
    /// The consumer's device-id source (see [`crate::DatabaseBootstrap`])
    /// failed to yield a device UUID. Named after the Tauri-store terminology used on the vault side
    /// (where these errors typically originate) rather than after the trait,
    /// so callers can pattern-match a single "device store lookup failed"
    /// arm regardless of which provider implementation is in play.
    #[error("Device store error: {0}")]
    DeviceStore(String),
    /// Legacy spelling retained for source compatibility with consumers that
    /// matched this public error variant before the `DeviceStore` rename.
    #[deprecated(note = "use HlcError::DeviceStore")]
    #[error("Device id provider error: {0}")]
    DeviceIdProvider(String),
}

/// A thread-safe, persistent HLC service.
#[derive(Clone)]
pub struct HlcService {
    hlc: Arc<Mutex<Option<HLC>>>,
}

impl HlcService {
    /// Creates a new HLC service. The HLC will be initialized on first database access.
    pub fn new() -> Self {
        HlcService {
            hlc: Arc::new(Mutex::new(None)),
        }
    }

    /// Create an HLC service with a fixed device UUID. Useful for tests
    /// and for consumers that already hold a persisted UUID and want to
    /// skip the provider indirection at construction time.
    ///
    /// Falls back to a random `ID::rand()` if the UUID's byte pattern is all
    /// zeros — `uhlc::ID` rejects the all-zero id.
    pub fn new_with_uuid(device_uuid: Uuid) -> Self {
        let hlc = build_hlc(ID::try_from(*device_uuid.as_bytes()).ok());

        HlcService {
            hlc: Arc::new(Mutex::new(Some(hlc))),
        }
    }

    /// Initializes this instance in-place from the given DB connection.
    ///
    /// Unlike [`Self::try_initialize`] this mutates the existing `Arc<Mutex<Option<HLC>>>`,
    /// so clones held by previously registered closures (e.g. the `current_hlc`
    /// UDF) immediately see the initialized state.
    pub fn initialize_in_place(
        &self,
        conn: &Connection,
        device_uuid: Uuid,
    ) -> Result<(), HlcError> {
        let hlc = Self::build_hlc_from_db(conn, device_uuid)?;

        let mut slot = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        *slot = Some(hlc);
        Ok(())
    }

    /// Factory: create and initialize a fresh HLC service from an already
    /// open DB connection and a device UUID. Preferred entry point for
    /// consumers that don't need to reuse an existing `HlcService` slot.
    pub fn try_initialize(conn: &Connection, device_uuid: Uuid) -> Result<Self, HlcError> {
        let hlc = Self::build_hlc_from_db(conn, device_uuid)?;

        Ok(HlcService {
            hlc: Arc::new(Mutex::new(Some(hlc))),
        })
    }

    /// Build an HLC for the given device UUID and fold in the latest
    /// timestamp persisted in this DB, so a restart cannot hand out timestamps
    /// already used in this file. Distinct from the module-level [`build_hlc`],
    /// which owns only the `uhlc` configuration.
    fn build_hlc_from_db(conn: &Connection, uuid: Uuid) -> Result<HLC, HlcError> {
        let node_id = ID::try_from(*uuid.as_bytes()).map_err(|e| {
            HlcError::ParseNodeId(format!("Invalid node ID format from device store: {e:?}"))
        })?;

        let hlc = build_hlc(Some(node_id));

        if let Some(last_timestamp) = Self::load_last_timestamp(conn)? {
            hlc.update_with_timestamp(&last_timestamp).map_err(|e| {
                HlcError::PersistedTimestampAhead {
                    persisted: last_timestamp.to_string(),
                    reason: format!("{e:?}"),
                }
            })?;
            reserve_after(&hlc, &last_timestamp);
        }

        Ok(hlc)
    }

    /// Generate a new timestamp and persist the new HLC state inside the
    /// caller's transaction.
    pub fn new_timestamp_and_persist<'tx>(
        &self,
        tx: &Transaction<'tx>,
    ) -> Result<Timestamp, HlcError> {
        let mut hlc_guard = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        let hlc = hlc_guard.as_mut().ok_or(HlcError::NotInitialized)?;

        let new_timestamp = draw(hlc);
        Self::persist_timestamp(tx, &new_timestamp)?;

        Ok(new_timestamp)
    }

    /// Create a local timestamp just after `remote` and persist it.
    ///
    /// The clear of a `UNIQUE` collision is a write of this store that must
    /// beat the claims it decides between and nothing later. A wall-clock
    /// `new_timestamp` could put it ahead of a write a peer made after those
    /// claims and has not sent yet, and that write would then lose LWW
    /// against the clear. So the stamp starts immediately after `remote`,
    /// unconditionally. The local HLC still observes `remote`, so later
    /// local timestamps stay monotonic; persistence keeps its high-water
    /// mark, which may be later than this causal clear stamp.
    pub(crate) fn timestamp_after_and_persist(
        &self,
        tx: &Transaction<'_>,
        remote: &str,
    ) -> Result<Timestamp, HlcError> {
        let remote_ts = Timestamp::from_str(remote).map_err(|e| {
            HlcError::Parse(format!("Failed to parse remote HLC '{remote}': {e:?}"))
        })?;
        let mut hlc_guard = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        let hlc = hlc_guard.as_mut().ok_or(HlcError::NotInitialized)?;
        hlc.update_with_timestamp(&remote_ts).map_err(|e| {
            HlcError::RemoteTimestampOutOfTolerance {
                hlc: remote.to_string(),
                reason: format!("{e:?}"),
            }
        })?;

        let next_time = remote_ts
            .get_time()
            .as_u64()
            .checked_add(1)
            .ok_or_else(|| HlcError::Parse("remote HLC successor overflowed".to_string()))?;
        let timestamp = Timestamp::new(NTP64(next_time), *hlc.get_id());
        Self::persist_remote_timestamp(tx, &timestamp.to_string())?;
        Ok(timestamp)
    }

    /// Generate a new timestamp without persisting it (read-side use).
    pub fn new_timestamp(&self) -> Result<Timestamp, HlcError> {
        let mut hlc_guard = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        let hlc = hlc_guard.as_mut().ok_or(HlcError::NotInitialized)?;

        Ok(draw(hlc))
    }

    /// Update the HLC with an external timestamp received during sync.
    pub fn update_with_timestamp(&self, timestamp: &Timestamp) -> Result<(), HlcError> {
        let mut hlc_guard = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        let hlc = hlc_guard.as_mut().ok_or(HlcError::NotInitialized)?;

        hlc.update_with_timestamp(timestamp)
            .map_err(|e| HlcError::Parse(format!("Failed to update HLC: {e:?}")))
    }

    /// Advances the HLC clock past a remote HLC timestamp string.
    ///
    /// Call this after applying remote CRDT changes to ensure all future local
    /// timestamps are strictly greater than any received remote timestamp.
    /// Without this, locally created rows can get HLC timestamps that are
    /// filtered out during push (causing incomplete rows on the server).
    /// The caller decides whether a failure is retryable.
    pub fn advance_past_remote(&self, hlc_string: &str) -> Result<(), HlcError> {
        if hlc_string.is_empty() {
            return Ok(());
        }
        let remote_ts = Timestamp::from_str(hlc_string).map_err(|e| {
            HlcError::Parse(format!(
                "Failed to parse remote HLC timestamp '{hlc_string}': {e:?}"
            ))
        })?;
        // Inlined rather than delegating to `update_with_timestamp` so a
        // drift refusal reports as clock skew and names the offending
        // timestamp, instead of inheriting that method's generic parse
        // wrapper — which sent readers of `ExceedingDeltaError` looking for
        // a corrupt persisted state.
        let mut hlc_guard = self.hlc.lock().map_err(|_| HlcError::MutexPoisoned)?;
        let hlc = hlc_guard.as_mut().ok_or(HlcError::NotInitialized)?;
        hlc.update_with_timestamp(&remote_ts)
            .map_err(|e| HlcError::RemoteTimestampOutOfTolerance {
                hlc: hlc_string.to_string(),
                reason: format!("{e:?}"),
            })
    }

    pub(crate) fn load_last_timestamp(conn: &Connection) -> Result<Option<Timestamp>, HlcError> {
        let query =
            format!("SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = ?1 AND type = 'hlc'");

        match conn.query_row(&query, params![HLC_TIMESTAMP_TYPE], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(state_str) => {
                let timestamp = Timestamp::from_str(&state_str).map_err(|e| {
                    HlcError::ParseTimestamp(format!("Invalid timestamp format: {e:?}"))
                })?;
                Ok(Some(timestamp))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(HlcError::Database(e)),
        }
    }

    /// Persists `hlc_string` inside the caller's transaction unless a
    /// timestamp at least as new is already stored, so the stored value never
    /// moves backwards. This is how a remote timestamp survives a restart:
    /// [`Self::advance_past_remote`] alone only moves the in-memory clock.
    pub fn persist_remote_timestamp(tx: &Transaction, hlc_string: &str) -> Result<(), HlcError> {
        let remote = Timestamp::from_str(hlc_string).map_err(|e| {
            HlcError::Parse(format!(
                "Failed to parse remote HLC timestamp '{hlc_string}': {e:?}"
            ))
        })?;
        match Self::load_last_timestamp(tx)? {
            Some(stored) if stored >= remote => Ok(()),
            _ => Self::persist_timestamp(tx, &remote),
        }
    }

    /// Persist a timestamp inside the caller's transaction.
    pub fn persist_timestamp(tx: &Transaction, timestamp: &Timestamp) -> Result<(), HlcError> {
        let timestamp_str = timestamp.to_string();
        tx.execute(
            &format!(
                "INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) VALUES (?1, 'hlc', ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value"
            ),
            params![HLC_TIMESTAMP_TYPE, timestamp_str],
        )?;
        Ok(())
    }
}

impl Default for HlcService {
    fn default() -> Self {
        Self::new()
    }
}

/// Compares two HLC timestamp strings numerically.
/// Format: `<time_decimal>/<node_id_hex>`.
///
/// Orders by the numeric time, then by the numeric hex node id (uhlc strips
/// leading zeros when serialising 16-byte node ids, so `"01"` and `"1"` are
/// the *same* node). Both parts are compared at any width, see
/// [`crate::crdt::hlc_order`]; nothing is parsed into a fixed-size integer.
///
/// **A malformed part counts as zero**, so a malformed or empty HLC compares
/// as "ancient" (oldest), the safe default for last-write-wins. The function
/// does not log: it runs in sort comparators.
pub fn compare_hlc_strings(a: &str, b: &str) -> std::cmp::Ordering {
    crate::crdt::hlc_order::compare(a, b)
}

/// Returns true if `a` is strictly newer than `b`.
pub fn hlc_is_newer(a: &str, b: &str) -> bool {
    compare_hlc_strings(a, b) == std::cmp::Ordering::Greater
}

/// Returns the maximum HLC timestamp string from an iterator, using numeric comparison.
pub fn hlc_max<'a>(iter: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    iter.max_by(|a, b| compare_hlc_strings(a, b))
}

/// Returns the minimum HLC timestamp string from an iterator, using numeric comparison.
///
/// Lexicographic `.min()` is unsafe on HLC strings: time components have
/// variable width (`"99/x"` lex-precedes `"100/x"`) and node-id hex digits
/// are not zero-padded.
pub fn hlc_min<'a>(iter: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    iter.min_by(|a, b| compare_hlc_strings(a, b))
}

/// The HLC right before `hlc` of the same node, its time lowered by one at
/// any width: a pull that starts from it brings `hlc` again. `None` when
/// nothing of that node lies before it (time zero) or `hlc` is malformed.
pub fn hlc_just_below(hlc: &str) -> Option<String> {
    crate::crdt::hlc_order::just_below(hlc)
}

/// The device that wrote `hlc`: its node id read back as the UUID uhlc was
/// built from. uhlc serialises the 16-byte id **little-endian** and strips
/// leading zeros, so the node part is 1 to 32 hex digits and the least
/// significant byte of the number is `uuid.as_bytes()[0]`. A missing or
/// malformed node part, or one wider than 32 digits, has no origin.
///
/// This is identity decoding. To order or compare HLCs use
/// [`compare_hlc_strings`]; to test the writer use [`hlc_is_from_node`].
pub fn hlc_origin(hlc: &str) -> Option<Uuid> {
    let (_, node) = hlc.split_once('/')?;
    if node.is_empty() || node.len() > 32 || !node.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let node = u128::from_str_radix(node, 16).ok()?;
    Some(Uuid::from_bytes(node.to_le_bytes()))
}

/// Returns true iff the HLC timestamp was written by `origin`. Returns
/// `false` for malformed HLCs (no `/`, non-hex node part). Uses the same
/// comparison as [`compare_hlc_strings`], see [`crate::crdt::hlc_order`].
pub fn hlc_is_from_node(hlc: &str, origin: &Uuid) -> bool {
    crate::crdt::hlc_order::is_node(hlc, u128::from_le_bytes(*origin.as_bytes()))
}

#[cfg(test)]
mod tests;
