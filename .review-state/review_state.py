"""Ledger of review findings across repeated reviews of one branch or pull request.

A reviewer that runs again on the same branch must not raise what the author
fixed or the operator rejected. This script keeps the findings of each branch in
the Git directory (``<git-common-dir>/review-state/<scope>.json``), shared by
all worktrees of a clone and never part of the working tree or of a commit.

Commands (all print JSON, except ``status``):

    reconcile            surface open findings whose anchors need inspection
    prior                what an earlier review found, for the next reviewer
    record --reviewed SHA   read a JSON array of findings on stdin, sort them
    link ID --thread T   remember the review thread a finding was posted as
    threads              read the state of those threads on stdin: a thread the
                         author resolved closes its finding
    reject ID --reason   a person rejects a finding; it is not reported again
    fix ID               a person marks a finding fixed
    reopen ID            take a fixed or rejected finding back
    status               the ledger as one line per finding
    forget               delete the ledger of this scope

``reconcile``, ``record`` and ``threads`` compare findings with the files, so
they refuse a working tree with uncommitted changes (``--allow-dirty``); and
``record`` refuses when HEAD is not the commit the review was made against.

A finding is identified by its stable ``key``, chosen by the reviewer once per
problem and reused from ``prior``. Its ``anchor`` locates the code: whitespace and blank
lines are ignored, and it must match exactly one place in the file (an anchor found in several
places is refused, and a resolved thread then settles nothing). Distinct findings may share an
anchor; line numbers and wording may change between runs without changing the identity.
"""

# Wrapped at 100 columns and left alone by formatters: this file is delivered into
# repositories whose ruff is configured for 88, 100 or other line lengths.
# fmt: off
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

# No bytecode cache for ledger_store: an untracked __pycache__ would make the tree unclean.
sys.dont_write_bytecode = True

from ledger_store import (  # noqa: E402
    FIXED,
    OPEN,
    REJECTED,
    TAGS,
    LedgerError,
    count_anchor,
    load,
    locked,
    normalize,
    save,
    status_lines,
)

DEFAULT_MIN_CONFIDENCE = 7
MAX_ANCHOR_LINES = 20


def _git(*args: str) -> str:
    result = subprocess.run(["git", *args], capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise LedgerError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout.strip()


def _git_config(key: str) -> str:
    result = subprocess.run(["git", "config", key], capture_output=True, text=True, check=False)
    return result.stdout.strip()


def _require_clean(allow_dirty: bool) -> None:
    if not allow_dirty and _git("status", "--porcelain", "--untracked-files=normal"):
        raise LedgerError(
            "the working tree has uncommitted changes: review a commit, or pass --allow-dirty"
        )


def _reviewed_head(reviewed: str) -> str:
    """HEAD, provided it is the commit the reviewer says it reviewed."""
    try:
        sha = _git("rev-parse", "--verify", f"{reviewed}^{{commit}}")
    except LedgerError as error:
        raise LedgerError(f"--reviewed {reviewed} is not a commit") from error
    head = _git("rev-parse", "HEAD")
    if sha != head:
        raise LedgerError(
            f"the branch moved: reviewed {sha[:12]}, HEAD is {head[:12]}; review again"
        )
    return head


def _now() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


def fingerprint(problem_key: str) -> str:
    return hashlib.sha256(problem_key.encode()).hexdigest()[:16]


def _scope_name(requested: str | None) -> str:
    raw = requested or _git("rev-parse", "--abbrev-ref", "HEAD")
    if raw in ("", "HEAD"):
        raise LedgerError("detached HEAD: pass --scope (for example pr-42)")
    # The hash keeps `feat/x` and `feat_x` apart after the name is made file-safe.
    return f"{re.sub(r'[^A-Za-z0-9._-]', '_', raw)}-{hashlib.sha256(raw.encode()).hexdigest()[:6]}"


def _ledger_path(scope: str | None) -> Path:
    common = Path(_git("rev-parse", "--path-format=absolute", "--git-common-dir"))
    return common / "review-state" / f"{_scope_name(scope)}.json"


def _repo_file(file: str) -> Path | None:
    """The file inside the current checkout, or None when it is gone."""
    root = Path(_git("rev-parse", "--show-toplevel")).resolve()
    path = (root / file).resolve()
    if not path.is_relative_to(root):
        raise LedgerError(f"{file}: path leaves the repository")
    return path if path.is_file() else None


def anchor_matches(file: str, anchor: list[str]) -> int:
    """In how many places the anchor is found in the file: 0 gone, 1 located, more ambiguous."""
    path = _repo_file(file)
    if path is None:
        return 0
    return count_anchor(path.read_text(encoding="utf-8", errors="replace"), anchor)


def _require(raw: dict[str, Any], key: str, kind: type, where: str) -> Any:
    value = raw.get(key)
    if not isinstance(value, kind) or isinstance(value, bool) or value in ("", None):
        raise LedgerError(f"{where}: `{key}` must be a non-empty {kind.__name__}")
    return value


def parse_finding(raw: Any, index: int) -> dict[str, Any]:
    where = f"finding {index}"
    if not isinstance(raw, dict):
        raise LedgerError(f"{where}: must be an object")
    file = _require(raw, "file", str, where)
    problem_key = _require(raw, "key", str, where)
    anchor = normalize(_require(raw, "anchor", str, where))
    if not anchor or len(anchor) > MAX_ANCHOR_LINES:
        raise LedgerError(
            f"{where}: `anchor` must be 1 to {MAX_ANCHOR_LINES} non-blank source lines"
        )
    severity, confidence = _require(raw, "severity", int, where), raw.get("confidence")
    if not 1 <= severity <= 5:
        raise LedgerError(f"{where}: `severity` must be 1 to 5")
    if not isinstance(confidence, int) or isinstance(confidence, bool) or not 0 <= confidence <= 10:
        raise LedgerError(f"{where}: `confidence` must be an integer from 0 to 10")
    tag = raw.get("tag")
    if not isinstance(tag, str) or tag not in TAGS:
        raise LedgerError(f"{where}: `tag` must be one of {sorted(TAGS)}")
    start = _require(raw, "start_line", int, where)
    end = raw.get("end_line", start)
    if not isinstance(end, int) or isinstance(end, bool) or end < start or start < 1:
        raise LedgerError(
            f"{where}: `start_line` and `end_line` must be lines, end not before start"
        )
    path = _repo_file(file)  # refuses a path that leaves the repository
    if path is not None:
        try:
            _git("ls-files", "--error-unmatch", "--", file)
        except LedgerError as error:
            raise LedgerError(f"{file}: finding anchors must refer to a tracked file") from error
        if anchor_matches(file, anchor) > 1:
            raise LedgerError(f"{file}: anchor matches multiple locations; add more context")
    return {
        "file": file,
        "anchor": anchor,
        "problem_key": problem_key,
        "fingerprint": fingerprint(problem_key),
        "title": _require(raw, "title", str, where),
        "details": _require(raw, "details", str, where),
        "tag": tag,
        "severity": severity,
        "confidence": confidence,
        "start_line": start,
        "end_line": end,
        "proposal": raw.get("proposal") if isinstance(raw.get("proposal"), str) else None,
        "matches": raw.get("matches") if isinstance(raw.get("matches"), str) else None,
    }


def _summary(entry: dict[str, Any]) -> dict[str, Any]:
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


def _find(ledger: dict[str, Any], finding_id: str) -> dict[str, Any]:
    for entry in ledger["findings"]:
        if entry["id"] == finding_id:
            found: dict[str, Any] = entry
            return found
    raise LedgerError(f"no finding {finding_id} in this ledger")


def _resolve(
    ledger: dict[str, Any], entry: dict[str, Any], status: str, by: str, reason: str
) -> None:
    entry["status"] = status
    entry["resolution"] = {"by": by, "reason": reason, "round": ledger["round"], "at": _now()}


def reconcile(ledger: dict[str, Any]) -> dict[str, Any]:
    needs_review = []
    for entry in ledger["findings"]:
        if entry["status"] == OPEN and anchor_matches(entry["file"], entry["anchor"]) != 1:
            needs_review.append(_summary(entry))
    return {"needs_review": needs_review}


def prior(ledger: dict[str, Any]) -> dict[str, Any]:
    groups: dict[str, list[dict[str, Any]]] = {OPEN: [], FIXED: [], REJECTED: []}
    for entry in ledger["findings"]:
        groups[entry["status"]].append(
            _summary(entry)
            | {
                "confidence": entry["confidence"],
                "details": entry["details"],
                "proposal": entry["proposal"],
            }
            | ({"anchor": "\n".join(entry["anchor"])} if entry["status"] != FIXED else {})
        )
    rounds = ledger.get("rounds", [])
    return {"round": ledger["round"], "head": rounds[-1]["head"] if rounds else None, **groups}


def record(
    ledger: dict[str, Any], findings: list[dict[str, Any]], min_confidence: int, head: str
) -> dict[str, Any]:
    ledger["round"] += 1
    rnd = ledger["round"]
    ledger.setdefault("rounds", []).append({"round": rnd, "head": head, "at": _now()})
    out: dict[str, Any] = {k: [] for k in ("new", "reopened", "still_open", "suppressed")}
    out |= {"round": rnd, "head": head, "below_threshold": 0}
    entries = ledger["findings"]
    touched: set[str] = set()
    for finding in findings:
        if finding["confidence"] < min_confidence:
            out["below_threshold"] += 1
            continue
        known = {e["fingerprint"]: e for e in entries}
        entry = (
            _find(ledger, finding["matches"])
            if finding["matches"]
            else known.get(finding["fingerprint"])
        )
        if entry is not None and entry["id"] in touched:
            continue  # the same problem twice in one run
        if entry is None:
            entry = {
                k: finding[k]
                for k in ("problem_key", "title", "details", "tag", "severity")
            }
            entry |= {"proposal": finding["proposal"], "confidence": finding["confidence"]}
            entry |= {
                "id": f"RV-{len(entries) + 1}",
                "status": OPEN,
                "first_round": rnd,
                "reopened": 0,
                "seen": 0,
            }
            entry["thread"] = None
            entries.append(entry)
            bucket = "new"
        elif entry["status"] == REJECTED:
            bucket = "suppressed"
        elif entry["status"] == FIXED:
            entry["status"], entry["reopened"], bucket = OPEN, entry["reopened"] + 1, "reopened"
            entry.pop("resolution", None)
            entry["thread"] = None
        else:
            bucket = "still_open"
        # The wording stays as it was first reported; only where the code is moves on.
        entry.update(
            {
                k: finding[k]
                for k in (
                    "file",
                    "anchor",
                    "problem_key",
                    "fingerprint",
                    "start_line",
                    "end_line",
                )
            }
        )
        entry["seen"] += 1
        entry["last_round"] = rnd
        touched.add(entry["id"])
        out[bucket].append(
            _summary(entry) | {"details": entry["details"], "proposal": entry["proposal"]}
        )
    out["not_raised_again"] = [
        _summary(e) for e in entries if e["status"] == OPEN and e["id"] not in touched
    ]
    return out


def link(ledger: dict[str, Any], entry: dict[str, Any], thread: str) -> dict[str, Any]:
    for other in ledger["findings"]:
        if other is not entry and other.get("thread") == thread:
            raise LedgerError(f"thread {thread} already belongs to {other['id']}")
    entry["thread"] = thread
    return _summary(entry)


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
                "thread": _require(item, "thread", str, where),
                "resolved": item["resolved"],
                "resolved_by": by if isinstance(by, str) and by else "the author",
            }
        )
    return states


def apply_threads(ledger: dict[str, Any], states: list[dict[str, Any]]) -> dict[str, Any]:
    """An author resolving a thread settles it: fixed if the code is gone, else dismissed."""
    out: dict[str, list[Any]] = {"fixed": [], "rejected": [], "unknown": []}
    by_thread = {e["thread"]: e for e in ledger["findings"] if e.get("thread")}
    for state in states:
        entry = by_thread.get(state["thread"])
        if entry is None:
            out["unknown"].append(state["thread"])
        elif state["resolved"] and entry["status"] == OPEN:
            matches = anchor_matches(entry["file"], entry["anchor"])
            if matches > 1:
                out.setdefault("ambiguous", []).append(_summary(entry))
            elif matches == 1:
                _resolve(
                    ledger,
                    entry,
                    REJECTED,
                    state["resolved_by"],
                    "thread resolved, the code is unchanged",
                )
                out["rejected"].append(_summary(entry))
            else:
                _resolve(
                    ledger, entry, FIXED, state["resolved_by"], "thread resolved, the code is gone"
                )
                out["fixed"].append(_summary(entry))
    return out


def _person(args: argparse.Namespace) -> str:
    return args.by or _git_config("user.name") or "operator"


def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--scope", help="ledger name; default: the current branch")
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("prior", "status", "forget"):
        sub.add_parser(name, parents=[common])
    for name in ("reconcile", "record", "threads"):
        cmd = sub.add_parser(name, parents=[common])
        cmd.add_argument(
            "--allow-dirty", action="store_true", help="compare with files that are not committed"
        )
        if name == "record":
            cmd.add_argument("--min-confidence", type=int, default=DEFAULT_MIN_CONFIDENCE)
            cmd.add_argument(
                "--reviewed",
                required=True,
                metavar="SHA",
                help="the commit the review was made against",
            )
    lnk = sub.add_parser("link", parents=[common])
    lnk.add_argument("id")
    lnk.add_argument("--thread", required=True)
    for name in ("reject", "fix", "reopen"):
        cmd = sub.add_parser(name, parents=[common])
        cmd.add_argument("id")
        cmd.add_argument("--by", help="who decided; default: git user.name")
        if name != "reopen":
            cmd.add_argument("--reason", required=name == "reject", default="")
    return parser


def _stdin_json() -> Any:
    try:
        return json.load(sys.stdin)
    except ValueError as error:
        raise LedgerError(f"stdin is not JSON: {error}") from error


def run(args: argparse.Namespace) -> Any:
    path = _ledger_path(args.scope)
    raw_findings: list[Any] = []
    thread_states: list[dict[str, Any]] = []
    if args.command == "record":
        if not DEFAULT_MIN_CONFIDENCE <= args.min_confidence <= 10:
            raise LedgerError("--min-confidence must be from 7 to 10")
        payload = _stdin_json()
        if not isinstance(payload, list):
            raise LedgerError("stdin must be a JSON array of findings")
        raw_findings = payload
    elif args.command == "threads":
        thread_states = parse_thread_states(_stdin_json())

    with locked(path):
        if _ledger_path(args.scope) != path:
            raise LedgerError("the review scope changed while waiting for the ledger lock")
        if args.command == "forget":
            path.unlink(missing_ok=True)
            return {"forgotten": path.name}
        if args.command in ("reconcile", "record", "threads"):
            _require_clean(args.allow_dirty)
        if args.command == "record":
            head = _reviewed_head(args.reviewed)
            findings = [parse_finding(item, i) for i, item in enumerate(raw_findings)]
            by_key: dict[str, dict[str, Any]] = {}
            for item in findings:
                if by_key.setdefault(item["problem_key"], item) != item:
                    key = item["problem_key"]
                    raise LedgerError(f"finding key {key!r} is used for multiple problems")
        ledger = load(path, _scope_name(args.scope))
        if args.command == "status":
            return status_lines(ledger)
        if args.command == "prior":
            return prior(ledger)
        if args.command == "reconcile":
            result = reconcile(ledger)
        elif args.command == "record":
            result = record(ledger, findings, args.min_confidence, head)
            if _ledger_path(args.scope) != path or _reviewed_head(args.reviewed) != head:
                raise LedgerError("the branch moved while recording; review the new head again")
        elif args.command == "threads":
            result = apply_threads(ledger, thread_states)
        else:
            entry = _find(ledger, args.id)
            if args.command == "link":
                result = link(ledger, entry, args.thread)
            elif args.command == "reopen":
                entry["status"] = OPEN
                entry.pop("resolution", None)
                entry["thread"] = None
                result = _summary(entry)
            else:
                status = REJECTED if args.command == "reject" else FIXED
                _resolve(ledger, entry, status, _person(args), args.reason or "marked fixed")
                result = _summary(entry)
        save(path, ledger)
        return result


def main(argv: list[str] | None = None) -> int:
    try:
        result = run(build_parser().parse_args(argv))
    except LedgerError as error:
        print(f"review-state: {error}", file=sys.stderr)
        return 2
    print(result if isinstance(result, str) else json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
