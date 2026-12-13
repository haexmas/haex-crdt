"""Commit-message rules of ``check.py``: ``agent-attribution`` and ``commit-format``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import re
import subprocess
from pathlib import Path

# Agent references in generated-with/by lines.
_AGENT = (
    r"(?:claude|anthropic|openai|chatgpt|codex|copilot|cursor(?:[ -]?agent)?|gemini|devin"
    r"|aider|codeium|windsurf|tabnine|junie)\b"
)
_AGENT_NAME = re.compile(
    r"(?:claude(?: code| opus(?: [0-9.]+)?| sonnet| haiku)?|anthropic|openai(?: codex)?"
    r"|chatgpt|codex|copilot|github copilot|cursor(?: agent)?|gemini|devin|aider|codeium"
    r"|windsurf|tabnine|junie)",
    re.IGNORECASE,
)
# An agent account is a no-reply or tool mailbox at its vendor, not any address on the
# vendor's domain: staff of those companies can be human co-authors.
_AGENT_EMAIL = re.compile(
    r"\b(?:no-?reply|claude|codex|chatgpt|gemini|cursor|cursoragent|copilot|devin|bot|agent)"
    r"@(?:anthropic\.com|openai\.com|cursor\.com|codeium\.com|windsurf\.com|tabnine\.com)\b",
    re.IGNORECASE,
)
_CO_AUTHOR = re.compile(
    r"^[ \t]*co-authored-by:[ \t]*(?P<name>[^<\n]+?)(?:[ \t]*<(?P<email>[^>\n]+)>)?[ \t]*$",
    re.IGNORECASE,
)
_GENERATED_ATTRIBUTION = re.compile(
    rf"\bgenerated[ \t]+(?:with|by)\b.*\b{_AGENT}", re.IGNORECASE
)
# Git prefixes the verbose-commit scissors line with core.commentChar/commentString.
_SCISSORS = " ------------------------ >8 ------------------------"

# Conventional Commits v1.0.0 with the standard types: ``type(scope)!: description``.
_HEADER = re.compile(
    r"(?:feat|fix|chore|docs|refactor|test|perf|build|ci|style|revert)"
    r"(?:\([^()\s][^()]*\))?!?: \S.*"
)
# ``git commit --fixup/--squash``: folded into their target by ``rebase --autosquash``.
_AUTOSQUASH = re.compile(r"(?:fixup|squash|amend)! ")


def _git_setting(root: Path | None, *keys: str) -> str | None:
    """The first of the Git settings ``keys`` that is set, or None (``auto`` counts as unset)."""
    for key in keys:
        result = subprocess.run(
            ["git", "config", "--get", key], cwd=root, capture_output=True, text=True, check=False
        )
        value = result.stdout.strip() if result.returncode == 0 else ""
        if value and value != "auto":
            return value
    return None


def git_cleanup(root: Path | None) -> dict[str, str]:
    """Return Git cleanup settings; an empty comment means the prefix is unknown."""
    comment = _git_setting(root, "core.commentString", "core.commentChar")
    if not comment:
        comment = "#" if root else ""
    return {
        "comment": comment,
        "cleanup": _git_setting(root, "commit.cleanup") or "default",
    }


def _attribution_findings(message: str) -> list[str]:
    """Lines of a commit message that credit an agent, as findings."""
    findings = []
    for line in message.splitlines():
        co_author = _CO_AUTHOR.match(line)
        if co_author:
            name = co_author.group("name").strip()
            email = co_author.group("email") or ""
            is_agent = bool(_AGENT_EMAIL.search(email)) or (
                _AGENT_NAME.fullmatch(name) is not None
                and (not email or "noreply" in email.lower())
            )
            if is_agent:
                findings.append(
                    f"agent-attribution: '{line.strip()}'. Agents leave no reference "
                    "to themselves in commits; remove the line."
                )
        if _GENERATED_ATTRIBUTION.search(line):
            findings.append(
                f"agent-attribution: '{line.strip()}'. Agents leave no reference "
                "to themselves in commits; remove the line."
            )
    return findings


def _format_findings(
    message: str, *, autosquash: bool, strip_comments: bool, comment: str
) -> list[str]:
    """The header of a commit message, as a finding when it is not a Conventional Commit."""
    # With comment stripping, Git drops comment lines after the hook ran: the header is the
    # first line it keeps. Otherwise Git keeps every line, comment lines included.
    header = next(
        (
            line
            for line in message.splitlines()
            if line.strip() and not (strip_comments and comment and line.startswith(comment))
        ),
        "",
    )
    if _HEADER.fullmatch(header) or (autosquash and _AUTOSQUASH.match(header)):
        return []
    return [
        f"commit-format: '{header}' is not a Conventional Commits header. Write "
        "`<type>(<scope>)!: <description>`, scope and `!` optional, with one of the types "
        "feat, fix, chore, docs, refactor, test, perf, build, ci, style, revert. "
        "A merge commit needs such a header too."
    ]


def message_findings(
    message: str,
    *,
    conventional: bool,
    autosquash: bool,
    stored: bool = False,
    comment: str = "#",
    cleanup: str = "default",
) -> list[str]:
    """Findings for one commit message.

    ``autosquash`` lets ``fixup!``/``squash!``/``amend!`` headers pass: fine for
    a commit being made, not for one about to land.

    ``stored`` marks a message read back from Git (``--commits``). It is checked
    whole: Git keeps a scissors line and comment lines given with ``-m``, so
    neither the cut below the scissors nor the skipping of comment lines, which
    only the cleanup of an edited message does, applies to it.

    A message not yet stored is checked as Git will clean it up: ``comment`` is the
    effective ``core.commentChar``/``core.commentString`` and ``cleanup`` the
    ``commit.cleanup`` mode. ``strip`` drops comment lines, ``scissors`` cuts below the
    scissors line, ``whitespace`` and ``verbatim`` keep both. The default mode depends on
    whether the message is edited, which the hook cannot see: it assumes an edited message
    and applies both. For the hook, attribution checks always exclude the verbose diff below
    the scissors marker; ``--commits`` checks the entire stored message, including any diff
    Git retained.
    """
    strip_comments = not stored and cleanup in ("default", "strip")
    scissors_message = message
    if not stored:
        # Match the configured prefix exactly; only an unknown prefix uses a wildcard.
        prefix = re.escape(comment) if comment else "."
        scissors = re.compile(rf"(?m)^{prefix}{re.escape(_SCISSORS)}[ \t]*$")
        scissors_message = scissors.split(message, maxsplit=1)[0]
    if not stored and cleanup in ("default", "scissors"):
        message = scissors_message
    findings = (
        _format_findings(
            message, autosquash=autosquash, strip_comments=strip_comments, comment=comment
        )
        if conventional
        else []
    )
    return findings + _attribution_findings(scissors_message)
