"""Validated, atomic and serialized storage for the review findings ledger."""

from __future__ import annotations

import json
import os
import tempfile
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

SCHEMA_VERSION = 1
OPEN, FIXED, REJECTED = "open", "fixed", "rejected"
TAGS = {
    "bug",
    "security",
    "performance",
    "maintainability",
    "compatibility",
    "architecture",
    "standards",
}


class LedgerError(Exception):
    """A usage or data problem the operator can fix; reported without a traceback."""


def _valid_entry(entry: Any) -> bool:
    if not isinstance(entry, dict):
        return False
    strings = ("id", "file", "fingerprint", "title", "details")
    integers = ("severity", "confidence", "start_line", "end_line", "seen", "reopened")
    if any(not isinstance(entry.get(key), str) or not entry[key] for key in strings):
        return False
    if any(
        not isinstance(entry.get(key), int) or isinstance(entry[key], bool) for key in integers
    ):
        return False
    if (
        entry["status"] not in (OPEN, FIXED, REJECTED)
        or not isinstance(entry["anchor"], list)
        or not all(isinstance(line, str) and line for line in entry["anchor"])
        or entry["tag"] not in TAGS
        or not 1 <= entry["severity"] <= 5
        or not 0 <= entry["confidence"] <= 10
        or entry["start_line"] < 1
        or entry["end_line"] < entry["start_line"]
        or entry["seen"] < 0
        or entry["reopened"] < 0
        or not isinstance(entry["problem_key"], str)
        or not entry["problem_key"]
        or entry.get("proposal") is not None
        and not isinstance(entry["proposal"], str)
        or "proposal" not in entry
        or entry.get("thread") is not None
        and not isinstance(entry["thread"], str)
        or entry.get("resolution") is not None
        and not isinstance(entry["resolution"], dict)
        or isinstance(entry.get("resolution"), dict)
        and any(
            not isinstance(entry["resolution"].get(key), str)
            for key in ("by", "reason", "at")
        )
    ):
        return False
    return True


def load(path: Path, scope: str) -> dict[str, Any]:
    if not path.exists():
        return {"version": SCHEMA_VERSION, "scope": scope, "round": 0, "findings": []}
    try:
        ledger = json.loads(path.read_text(encoding="utf-8"))
        valid = (
            isinstance(ledger, dict)
            and ledger.get("version") == SCHEMA_VERSION
            and isinstance(ledger.get("scope"), str)
            and ledger["scope"] == scope
            and isinstance(ledger.get("round"), int)
            and not isinstance(ledger["round"], bool)
            and ledger["round"] >= 0
            and isinstance(ledger.get("findings"), list)
            and all(_valid_entry(entry) for entry in ledger["findings"])
            and isinstance(ledger.get("rounds", []), list)
            and all(
                isinstance(item, dict)
                and isinstance(item.get("head"), str)
                and isinstance(item.get("round"), int)
                for item in ledger.get("rounds", [])
            )
        )
    except (ValueError, KeyError, TypeError) as error:
        raise LedgerError(f"{path} is not a valid ledger ({error!r}); fix or `forget` it") from error
    if not valid:
        raise LedgerError(f"{path} is not a valid ledger; fix or `forget` it")
    return ledger


def save(path: Path, ledger: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8") as tmp:
        json.dump(ledger, tmp, indent=2, ensure_ascii=False)
        tmp.write("\n")
    os.replace(tmp.name, path)


@contextmanager
def locked(path: Path) -> Iterator[None]:
    """Hold an OS lock for this scope across the ledger's read-modify-write cycle."""
    path.parent.mkdir(parents=True, exist_ok=True)
    lock_path = path.with_suffix(path.suffix + ".lock")
    with lock_path.open("a+b") as lock_file:
        if os.name == "nt":
            import msvcrt

            if lock_path.stat().st_size == 0:
                lock_file.write(b"\0")
                lock_file.flush()
            lock_file.seek(0)
            msvcrt.locking(lock_file.fileno(), msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                lock_file.seek(0)
                msvcrt.locking(lock_file.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)
