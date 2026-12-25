"""Findings as review threads: linking them, settling them, and the fields they show."""

# Left alone by formatters, like review_state.py: delivered into other repositories.
# fmt: off
from __future__ import annotations

from collections.abc import Callable
from datetime import UTC, datetime
from typing import Any

from ledger_store import FIXED, OPEN, REJECTED, LedgerError

Locator = Callable[[dict[str, Any]], tuple[int, bool]]


def _now() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


def require(raw: dict[str, Any], key: str, kind: type, where: str) -> Any:
    value = raw.get(key)
    if not isinstance(value, kind) or isinstance(value, bool) or value in ("", None):
        raise LedgerError(f"{where}: `{key}` must be a non-empty {kind.__name__}")
    return value


def summary(entry: dict[str, Any]) -> dict[str, Any]:
    keys = (
        "id",
        "problem_key",
        "file",
        "title",
        "tag",
        "severity",
        "confidence",
        "start_line",
        "end_line",
        "status",
        "seen",
    )
    extra = {"resolution": entry.get("resolution"), "thread": entry.get("thread")}
    result = {key: entry[key] for key in keys} | extra
    result["key"] = result.pop("problem_key")
    return result


def resolve(
    ledger: dict[str, Any], entry: dict[str, Any], status: str, by: str, reason: str
) -> None:
    entry["status"] = status
    entry["resolution"] = {"by": by, "reason": reason, "round": ledger["round"], "at": _now()}


def link(ledger: dict[str, Any], entry: dict[str, Any], thread: str) -> dict[str, Any]:
    for other in ledger["findings"]:
        if other is not entry and other.get("thread") == thread:
            raise LedgerError(f"thread {thread} already belongs to {other['id']}")
    if entry.get("thread") not in (None, thread):
        raise LedgerError(
            f"{entry['id']} is already linked to thread {entry['thread']}; do not post it again "
            "(`reopen` drops the link when that thread no longer exists)"
        )
    entry["thread"] = thread
    return summary(entry)


def parse_thread_states(raw: Any) -> list[dict[str, Any]]:
    if not isinstance(raw, list):
        raise LedgerError("stdin must be a JSON array of thread states")
    states = []
    for index, item in enumerate(raw):
        where = f"thread state {index}"
        if not isinstance(item, dict) or not isinstance(item.get("resolved"), bool):
            raise LedgerError(f"{where}: needs `thread` and a boolean `resolved`")
        by = item.get("resolved_by")
        states.append(
            {
                "thread": require(item, "thread", str, where),
                "resolved": item["resolved"],
                "resolved_by": by if isinstance(by, str) and by else "the author",
            }
        )
    return states


def apply_threads(
    ledger: dict[str, Any], states: list[dict[str, Any]], located: Locator
) -> dict[str, Any]:
    """An author resolving a thread settles it, as far as the code tells how.

    ``located(entry)`` is (number of places the anchor matches, whether the file exists). A
    finding whose code was there when it was reported is fixed when that code is gone from the
    file, else dismissed. One about deleted code (``anchored`` false) is fixed when exactly
    that code is back. Everything else proves nothing and is left open for inspection: the
    file is gone, the deleted code is still absent (it may be fixed differently), or a finding
    recorded before ``anchored`` existed has no anchor left.
    """
    out: dict[str, list[Any]] = {"fixed": [], "rejected": [], "unknown": []}
    by_thread = {e["thread"]: e for e in ledger["findings"] if e.get("thread")}
    for state in states:
        entry = by_thread.get(state["thread"])
        if entry is None:
            out["unknown"].append(state["thread"])
            continue
        if not state["resolved"] or entry["status"] != OPEN:
            continue
        matches, file_exists = located(entry)
        anchored = entry.get("anchored")
        proven = matches == 1 or (matches == 0 and bool(anchored) and file_exists)
        if not proven:
            out.setdefault("ambiguous", []).append(summary(entry))
            continue
        if anchored is False:
            fixed, why = True, "the removed code is back"
        else:
            fixed = matches == 0
            why = "the code is gone" if fixed else "the code is unchanged"
        status, bucket = (FIXED, "fixed") if fixed else (REJECTED, "rejected")
        resolve(ledger, entry, status, state["resolved_by"], f"thread resolved, {why}")
        out[bucket].append(summary(entry))
    return out
