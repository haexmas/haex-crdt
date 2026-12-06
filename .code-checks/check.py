#!/usr/bin/env python3
"""Mechanical checks for rules an agent otherwise only reads as prose.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule; do not
edit this copy, the next ``spaex install`` overwrites it.

Rules:

- ``max-lines``: a hand-maintained source file has at most 500 lines.
- ``inline-tests``: test code lives in a test file, not in a production file.
  A test file is one in a ``test``/``tests``/``__tests__``/``spec``/``e2e``
  directory, with ``test``/``tests``/``spec`` as a part of its name, or matching
  a ``test_files`` pattern of the repository.
- ``worktree`` (``--hook`` only): commits are made in a linked worktree, not
  in the primary checkout.

Usage:

    python3 .code-checks/check.py              every tracked file (CI)
    python3 .code-checks/check.py --hook       staged files plus ``worktree`` (pre-commit)
    python3 .code-checks/check.py --baseline   record today's violations as accepted

``.code-checks.json`` at the repository root belongs to the repository, not to
the molecule. ``exclude`` lists shell-style patterns for files that are not
hand-maintained (``*`` also crosses ``/``); ``test_files`` lists patterns for
test files the built-in naming convention does not recognise; ``baseline``
holds the violations that existed at adoption. A baselined file may not grow, and an entry that is
no longer needed is itself a finding, so the baseline only ever shrinks.

Exit codes: 0 clean, 1 findings, 2 the check itself could not run.
"""

from __future__ import annotations

import argparse
import fnmatch
import json
import re
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

CONFIG_NAME = ".code-checks.json"
MAX_LINES = 500
SOURCE_SUFFIXES = frozenset(
    {
        ".c", ".cc", ".cpp", ".cs", ".css", ".go", ".h", ".hpp", ".html", ".java",
        ".js", ".jsx", ".cjs", ".mjs", ".kt", ".php", ".py", ".rb", ".rs", ".scss",
        ".sh", ".svelte", ".swift", ".ts", ".tsx", ".vue",
    }
)  # fmt: skip
_TEST_DIRECTORIES = frozenset({"test", "tests", "__tests__", "spec", "e2e"})
# ``test_x.py``, ``x.test.ts``, ``x_tests.rs``, ``tests.rs`` / ``XTest.java``, ``XSpec.kt``.
_TEST_FILE_NAME = re.compile(
    r"(?:^|[._-])(?:test|tests|spec)(?:[._-]|$)|^conftest$|[a-z0-9](?:Test|Tests|Spec)$"
)


def _pattern(expression: str) -> re.Pattern[bytes]:
    return re.compile(expression.encode(), re.MULTILINE)


# JavaScript has no naming rule every runner shares (``scripts/check-x.ts`` run by
# ``node --test`` is a test file), so the name alone cannot tell a test file from
# a production module. What can: a module that defines tests and also exports
# something is production code with tests in it. Vitest's in-source block is one
# by definition.
_JS_IN_SOURCE = _pattern(r"\bimport\.meta\.vitest\b")
_JS_TEST_DEFINITION = _pattern(
    r"^[ \t]*(?:(?:describe|it|test)(?:\.\w+)*[ \t]*\([ \t]*['\"`]|Deno\.test[ \t]*\()"
)
_JS_EXPORT = _pattern(
    r"^[ \t]*export\b|\bmodule\.exports\b|^[ \t]*exports\.\w+[ \t]*="
)


def _mask_js_literals_and_comments(data: bytes) -> bytes:
    """Blank JS strings and comments so marker matching only sees code."""
    masked = bytearray(data)
    index = 0
    while index < len(data):
        current = data[index]
        if current in (ord("'"), ord('"'), ord("`")):
            quote = current
            start = index
            index += 1
            while index < len(data):
                if data[index] == ord("\\"):
                    index += 2
                elif data[index] == quote:
                    index += 1
                    break
                else:
                    index += 1
            end = min(index, len(data))
        elif data[index:index + 2] == b"//":
            start = index
            newline = data.find(b"\n", index + 2)
            index = len(data) if newline < 0 else newline
            end = index
        elif data[index:index + 2] == b"/*":
            start = index
            close = data.find(b"*/", index + 2)
            index = len(data) if close < 0 else close + 2
            end = index
        else:
            index += 1
            continue
        keep_quotes = data[start] in (ord("'"), ord('"'), ord("`"))
        for offset in range(start, end):
            if keep_quotes and offset in (start, end - 1):
                continue
            if masked[offset] not in (ord("\n"), ord("\r")):
                masked[offset] = ord(" ")
    return bytes(masked)


def _js_tests(data: bytes) -> re.Match[bytes] | None:
    code = _mask_js_literals_and_comments(data)
    in_source = _JS_IN_SOURCE.search(code)
    if in_source:
        return in_source
    definition = _JS_TEST_DEFINITION.search(data)
    return definition if definition and _JS_EXPORT.search(code) else None


_C_TESTS = _pattern(
    r"^[ \t]*(?:TEST|TEST_F|TEST_P|TYPED_TEST|TEST_CASE|SCENARIO|"
    r"BOOST_AUTO_TEST_CASE|BOOST_FIXTURE_TEST_CASE)[ \t]*\("
).search
_JVM_TESTS = _pattern(r"^[ \t]*@(?:Test|ParameterizedTest)\b").search
# Whitespace and comments between Rust attributes and the item they belong to.
# Every alternative can match a given stretch of text in exactly one way (a line
# comment runs to the end of its line, a block comment to its first ``*/``), and
# the repetition is not nested. Either kind of ambiguity makes the search try
# every grouping of a few comment lines, which takes minutes instead of microseconds.
_RUST_GAP = r"(?:\s|//[^\n]*(?![^\n])|/\*(?:[^*]|\*(?!/))*\*/)*"
# What finds test code in a file of each language. Only asked about files that
# are not test files, so a pattern may be as plain as the framework's own marker.
_INLINE_TESTS: dict[str, Callable[[bytes], "re.Match[bytes] | None"]] = {
    # ``#[cfg(test)]``, optional comments/attributes, then a module that opens a
    # body. The bare declaration ``#[cfg(test)] mod tests;`` is the intended form.
    ".rs": _pattern(
        rf"#\[cfg\(test\)\]{_RUST_GAP}(?:#\[[^\]]*\]{_RUST_GAP})*"
        r"(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{"
    ).search,
    # Module-level only: a method named ``test_connection`` is production code.
    ".py": _pattern(r"^(?:async[ \t]+)?def test_\w*[ \t]*\(|^class \w+\(.*\bTestCase\b.*\):").search,
    ".go": _pattern(r"^func Test\w*\([ \t]*\w+[ \t]+\*testing\.T[ \t]*\)").search,
    ".cs": _pattern(r"^[ \t]*\[(?:Test|TestMethod|TestCase|Fact|Theory)\b[^\]]*\]").search,
    ".swift": _pattern(r":[ \t]*XCTestCase\b|^[ \t]*@Test\b").search,
    ".php": _pattern(r"\bextends[ \t]+\\?(?:\w+\\)*TestCase\b").search,
    ".rb": _pattern(r"<[ \t]*(?:Minitest::Test|Test::Unit::TestCase)\b").search,
    **{suffix: _js_tests for suffix in (".js", ".jsx", ".cjs", ".mjs", ".ts", ".tsx")},
    **{suffix: _C_TESTS for suffix in (".c", ".cc", ".cpp", ".h", ".hpp")},
    **{suffix: _JVM_TESTS for suffix in (".java", ".kt")},
}


class CheckError(Exception):
    """The check could not run; reported on stderr with exit code 2."""


def _git(root: Path | None, *args: str) -> str:
    try:
        result = subprocess.run(
            ["git", *args], cwd=root, capture_output=True, text=True, check=False
        )
    except OSError as exc:
        raise CheckError(f"could not run git: {exc}") from exc
    if result.returncode != 0:
        raise CheckError(result.stderr.strip() or f"git {args[0]} failed")
    return result.stdout


def _load_config(root: Path, *, staged: bool = False) -> dict:
    path = root / CONFIG_NAME
    try:
        if staged:
            tracked = subprocess.run(
                ["git", "ls-files", "--error-unmatch", "--", CONFIG_NAME],
                cwd=root,
                capture_output=True,
                check=False,
            )
            if tracked.returncode != 0:
                return {}
            result = subprocess.run(
                ["git", "show", f":./{CONFIG_NAME}"],
                cwd=root,
                capture_output=True,
                check=False,
            )
            if result.returncode != 0:
                raise CheckError(result.stderr.decode(errors="replace").strip())
            config = json.loads(result.stdout.decode("utf-8"))
        else:
            if not path.exists():
                return {}
            config = json.loads(path.read_text(encoding="utf-8"))
    except CheckError:
        raise
    except (OSError, ValueError) as exc:
        raise CheckError(f"{CONFIG_NAME} is not readable JSON: {exc}") from exc
    baseline = config.get("baseline", {}) if isinstance(config, dict) else None
    well_formed = (
        isinstance(baseline, dict)
        and isinstance(config.get("exclude", []), list)
        and all(isinstance(item, str) for item in config.get("exclude", []))
        and isinstance(config.get("test_files", []), list)
        and all(isinstance(item, str) for item in config.get("test_files", []))
        and isinstance(baseline.get("max-lines", {}), dict)
        and all(
            isinstance(path, str) and type(lines) is int and lines > MAX_LINES
            for path, lines in baseline.get("max-lines", {}).items()
        )
        and isinstance(baseline.get("inline-tests", []), list)
        and all(isinstance(path, str) for path in baseline.get("inline-tests", []))
    )
    if not well_formed:
        raise CheckError(
            f'{CONFIG_NAME} must look like {{"exclude": [...], "test_files": [...], "baseline": '
            '{"max-lines": {"<path>": <lines>}, "inline-tests": ["<path>"]}}'
        )
    return config


def _candidates(root: Path, *, staged: bool, exclude: list[str]) -> list[str]:
    """Repo-relative source files to check, in a stable order."""
    listing = (
        ("diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z")
        if staged
        else ("ls-files", "-z")
    )
    return sorted(
        path
        for path in _git(root, *listing).split("\0")
        if path
        and Path(path).suffix in SOURCE_SUFFIXES
        and not any(fnmatch.fnmatch(path, pattern) for pattern in exclude)
        and (staged or (root / path).is_file())
    )


def _is_test_file(path: str, declared: list[str]) -> bool:
    if any(fnmatch.fnmatch(path, pattern) for pattern in declared):
        return True
    *directories, name = path.split("/")
    if any(directory.lower() in _TEST_DIRECTORIES for directory in directories):
        return True
    return _TEST_FILE_NAME.search(Path(name).stem) is not None


def _scan(
    root: Path, paths: list[str], test_files: list[str], *, staged: bool = False
) -> tuple[dict[str, int], dict[str, int]]:
    """Return oversized files with their line count and inline tests with their line.

    Hook mode reads the index so it checks exactly what the commit will contain.
    """
    oversized: dict[str, int] = {}
    inline_tests: dict[str, int] = {}
    for path in paths:
        if staged:
            result = subprocess.run(
                ["git", "show", f":./{path}"], cwd=root, capture_output=True, check=False
            )
            if result.returncode != 0:
                raise CheckError(result.stderr.decode(errors="replace").strip())
            data = result.stdout
        else:
            data = (root / path).read_bytes()
        lines = data.count(b"\n") + (1 if data and not data.endswith(b"\n") else 0)
        if lines > MAX_LINES:
            oversized[path] = lines
        find_tests = _INLINE_TESTS.get(Path(path).suffix)
        if find_tests is not None and not _is_test_file(path, test_files):
            match = find_tests(data)
            if match:
                inline_tests[path] = data.count(b"\n", 0, match.start()) + 1
    return oversized, inline_tests


def _in_primary_checkout(root: Path) -> bool:
    git_dir = Path(_git(root, "rev-parse", "--absolute-git-dir").strip())
    common_dir = root / _git(root, "rev-parse", "--git-common-dir").strip()
    return git_dir.resolve() == common_dir.resolve()


def _findings(
    oversized: dict[str, int],
    inline_tests: dict[str, int],
    baseline: dict,
    *,
    report_stale: bool,
) -> list[str]:
    allowed_lines: dict[str, int] = baseline.get("max-lines", {})
    allowed_inline: list[str] = baseline.get("inline-tests", [])
    findings: list[str] = []
    for path, lines in oversized.items():
        allowed = allowed_lines.get(path)
        if allowed is None:
            findings.append(
                f"{path}: max-lines: {lines} lines, the limit is {MAX_LINES}. "
                "Split the file along its responsibilities."
            )
        elif lines > allowed:
            findings.append(
                f"{path}: max-lines: {lines} lines, baseline allows {allowed}. "
                "A baselined file may shrink but not grow; move the addition to its own file."
            )
        elif lines < allowed:
            findings.append(
                f"{path}: max-lines: baseline allows {allowed} lines, current size is {lines}. "
                f"Lower the baseline entry to {lines} before this reduction can pass."
            )
    for path, line in inline_tests.items():
        if path not in allowed_inline:
            findings.append(
                f"{path}:{line}: inline-tests: test code in a production file. Move it "
                "to its own test file (Rust: keep only `#[cfg(test)] mod tests;`)."
            )
    if report_stale:
        stale = [p for p in allowed_lines if p not in oversized]
        stale += [p for p in allowed_inline if p not in inline_tests]
        findings.extend(
            f"{CONFIG_NAME}: baseline: '{path}' no longer needs its entry; remove it."
            for path in stale
        )
    return findings


def _write_baseline(
    root: Path, config: dict, oversized: dict[str, int], inline_tests: dict[str, int]
) -> None:
    config["baseline"] = {"max-lines": oversized, "inline-tests": sorted(inline_tests)}
    (root / CONFIG_NAME).write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--hook", action="store_true", help="pre-commit: staged files only")
    mode.add_argument(
        "--baseline", action="store_true", help="accept today's violations (operator only)"
    )
    args = parser.parse_args(argv)

    try:
        root = Path(_git(None, "rev-parse", "--show-toplevel").strip())
        config = _load_config(root, staged=args.hook)
        paths = _candidates(root, staged=args.hook, exclude=config.get("exclude", []))
        oversized, inline_tests = _scan(
            root, paths, config.get("test_files", []), staged=args.hook
        )
        if args.baseline:
            _write_baseline(root, config, oversized, inline_tests)
            print(
                f"code-checks: recorded {len(oversized)} oversized file(s) and "
                f"{len(inline_tests)} file(s) with inline tests in {CONFIG_NAME}."
            )
            return 0
        findings = _findings(
            oversized, inline_tests, config.get("baseline", {}), report_stale=not args.hook
        )
        if args.hook and _in_primary_checkout(root):
            findings.insert(
                0,
                "worktree: this commit is being made in the primary checkout. Author "
                "changes in a linked worktree: git worktree add <path> -b <branch>.",
            )
    except CheckError as exc:
        print(f"code-checks: {exc}", file=sys.stderr)
        return 2

    for finding in findings:
        print(finding)
    if findings:
        print(f"code-checks: {len(findings)} finding(s).", file=sys.stderr)
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
