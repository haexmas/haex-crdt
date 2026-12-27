"""Validated, atomic and serialized storage for the review findings ledger."""

# Left alone by formatters, like review_state.py: delivered into other repositories.
# fmt: off
from __future__ import annotations

import json
import os
import sys
import tempfile
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import Any

# Raised whenever a field changes what the ledger means, so that an older script sharing the
# clone refuses the file: version 2 brought `problem_key`, version 3 `anchored` and `offset`.
SCHEMA_VERSION = 3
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
    return not (
        entry["status"] not in (OPEN, FIXED, REJECTED)
        or not isinstance(entry["anchor"], list)
        or not all(isinstance(line, str) and line for line in entry["anchor"])
        or entry["tag"] not in TAGS
        or not isinstance(entry.get("anchored", False), bool)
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
    )


def _adopt_legacy_keys(ledger: Any) -> None:
    """Give findings recorded before ``key`` existed a key, so no rejection is lost.

    The key is derived from the old fingerprint. A reviewer links a finding it raises
    again to such an entry with ``matches``; ``prior`` shows the entry's id.
    """
    findings = ledger.get("findings") if isinstance(ledger, dict) else None
    for entry in findings if isinstance(findings, list) else []:
        if isinstance(entry, dict) and "problem_key" not in entry:
            fingerprint = entry.get("fingerprint")
            if isinstance(fingerprint, str) and fingerprint:
                entry["problem_key"] = f"legacy-{fingerprint}"


def empty(scope: str) -> dict[str, Any]:
    return {"version": SCHEMA_VERSION, "scope": scope, "round": 0, "findings": []}


def load(path: Path, scope: str) -> dict[str, Any]:
    if not path.exists():
        return empty(scope)
    try:
        ledger: dict[str, Any] = json.loads(path.read_text(encoding="utf-8"))
        version = ledger.get("version") if isinstance(ledger, dict) else None
        if isinstance(version, int) and version > SCHEMA_VERSION:
            raise LedgerError(
                f"{path} has version {version}, written by a newer review-discipline; update "
                "this checkout's copy (`forget` would drop its findings)"
            )
        if version == 1:
            _adopt_legacy_keys(ledger)
        if version in (1, 2):
            ledger["version"] = SCHEMA_VERSION
        valid = (
            isinstance(ledger, dict)
            and ledger.get("version") == SCHEMA_VERSION
            and isinstance(ledger.get("scope"), str)
            and ledger["scope"] == scope
            and isinstance(ledger.get("round"), int)
            and not isinstance(ledger["round"], bool)
            and ledger["round"] >= 0
            and isinstance(ledger.get("findings"), list)
            and isinstance(ledger.get("offset", 0), int)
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
        raise LedgerError(
            f"{path} is not a valid ledger ({error!r}); fix or `forget` it"
        ) from error
    if not valid:
        raise LedgerError(f"{path} is not a valid ledger; fix or `forget` it")
    return ledger


def save(path: Path, ledger: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8") as tmp:
        json.dump(ledger, tmp, indent=2, ensure_ascii=False)
        tmp.write("\n")
    os.replace(tmp.name, path)


def normalize(text: str) -> list[str]:
    """Lines with runs of whitespace collapsed, blank lines dropped."""
    lines = (" ".join(line.split()) for line in text.splitlines())
    return [line for line in lines if line]


def count_anchor(text: str, anchor: list[str]) -> int:
    """How many places in ``text`` the anchor lines match, ignoring whitespace."""
    lines, size = normalize(text), len(anchor)
    return sum(lines[i : i + size] == anchor for i in range(len(lines) - size + 1))


def status_lines(ledger: dict[str, Any]) -> str:
    rows = [f"scope {ledger['scope']}, round {ledger['round']}"]
    for e in ledger["findings"]:
        why = (
            f" ({e['resolution']['by']}: {e['resolution']['reason']})"
            if e.get("resolution")
            else ""
        )
        where = f"{e['file']}:{e['start_line']}"
        rows.append(f"{e['id']}  {e['status']:<8} s{e['severity']} {where}  {e['title']}{why}")
    return "\n".join(rows)


@contextmanager
def _locked_file(lock_path: Path) -> Iterator[None]:
    with lock_path.open("a+b") as lock_file:
        if sys.platform == "win32":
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


@contextmanager
def locked(path: Path) -> Iterator[None]:
    """Hold both historical lock names across the ledger's read-modify-write cycle."""
    path.parent.mkdir(parents=True, exist_ok=True)
    lock_paths = sorted({path.with_suffix(".lock"), path.with_suffix(path.suffix + ".lock")})
    with ExitStack() as stack:
        for lock_path in lock_paths:
            stack.enter_context(_locked_file(lock_path))
        yield
