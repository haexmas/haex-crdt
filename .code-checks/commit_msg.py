"""Commit-message rules of ``check.py``: ``agent-attribution`` and ``commit-format``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import os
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
# The prefixes Git tries for ``core.commentChar=auto``, in its order.
_AUTO_PREFIXES = "#;@!$%^&|:"

# Conventional Commits v1.0.0 with the standard types: ``type(scope)!: description``.
_HEADER = re.compile(
    r"(?:feat|fix|chore|docs|refactor|test|perf|build|ci|style|revert)"
    r"(?:\([^()\s][^()]*\))?!?: \S.*"
)
# ``git commit --fixup/--squash``: folded into their target by ``rebase --autosquash``.
_AUTOSQUASH = re.compile(r"(?:fixup|squash|amend)! ")


def _git_setting(root: Path | None, *keys: str) -> str | None:
    """The first of the Git settings ``keys`` that is set, or None."""
    for key in keys:
        result = subprocess.run(
            ["git", "config", "--get", key], cwd=root, capture_output=True, text=True, check=False
        )
        # Only the newline goes: a comment string may end in a space, as in "# ".
        value = result.stdout.removesuffix("\n") if result.returncode == 0 else ""
        if value:
            return value
    return None


def git_cleanup(root: Path | None) -> dict:
    """Return Git cleanup settings; an empty comment means the prefix is unknown."""
    comment = _git_setting(root, "core.commentString", "core.commentChar")
    if comment == "auto":
        comment = ""  # Git picks a prefix no line starts with: skip no line
    elif not comment:
        comment = "#" if root else ""
    return {
        "comment": comment,
        "cleanup": _git_setting(root, "commit.cleanup") or "default",
        # Git sets this for its hooks when no editor is used (``-m``, ``-F``).
        "edited": os.environ.get("GIT_EDITOR") != ":",
    }


def _auto_comment(message: str) -> str:
    """The prefix Git picked for ``core.commentChar=auto``, read off its own template.

    The template ends the edited message, or stands above the scissors line of a verbose
    one. A trailing block counts as the template only with three lines or more and a bare
    prefix line among them, which Git writes and prose rarely does; and only with a prefix
    Git had a reason to pick: it takes the first one that starts no line of the message, so
    every earlier one has to start a line. Empty otherwise.
    """
    lines = message.rstrip().splitlines()
    starts = {line[:1] for line in lines}

    def pickable(prefix: str) -> bool:
        return starts.issuperset(_AUTO_PREFIXES[: _AUTO_PREFIXES.index(prefix)])

    scissors = re.search(rf"(?m)^([{_AUTO_PREFIXES}]){re.escape(_SCISSORS)}[ \t]*$", message)
    if scissors:
        return scissors[1] if pickable(scissors[1]) else ""
    last = re.match(rf"([{_AUTO_PREFIXES}])(?:[ \t]|$)", lines[-1]) if lines else None
    if not last:
        return ""
    prefix = last[1]
    if not pickable(prefix):
        return ""
    block = []
    for line in reversed(lines):
        if not line.startswith(prefix):
            break
        block.append(line.rstrip())
    return prefix if len(block) >= 3 and prefix in block else ""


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
    edited: bool = True,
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
    scissors line, ``whitespace`` and ``verbatim`` keep both. A message that is not ``edited``
    is kept like ``whitespace`` in the default and ``scissors`` modes. Attribution is checked in everything Git may keep: text
    below the scissors line is left out only in ``scissors`` mode or when it is the diff of a
    verbose commit, and comment lines only in ``strip`` mode. ``--commits`` checks the entire
    stored message, including any diff Git retained.
    """
    scissors_message = message
    below: list[str] = []
    if not stored:
        comment = comment or (_auto_comment(message) if edited else "")
        # Match the configured prefix exactly; only an unknown prefix uses a wildcard.
        prefix = re.escape(comment) if comment else "."
        scissors = re.compile(rf"(?m)^{prefix}{re.escape(_SCISSORS)}[ \t]*$")
        above, *below = scissors.split(message, maxsplit=1)
    if not edited and cleanup in ("default", "scissors"):
        cleanup = "whitespace"
    strip_comments = not stored and cleanup in ("default", "strip")
    if not stored:
        # ``git commit -v``: a patch, or a submodule log with ``diff.submodule=log``.
        verbose_diff = (
            edited
            and bool(below)
            and re.search(r"(?m)^(?:diff --git |Submodule \S+ )", below[0]) is not None
        )
        # An unknown prefix proves no scissors line: keep what stands below it in view.
        if cleanup == "scissors" and comment or verbose_diff:
            scissors_message = above
    attributed = scissors_message
    if not stored and cleanup == "strip" and comment:
        attributed = "\n".join(
            line for line in attributed.splitlines() if not line.startswith(comment)
        )
    if not stored and below and cleanup in ("default", "scissors"):
        message = above
    findings = (
        _format_findings(
            message, autosquash=autosquash, strip_comments=strip_comments, comment=comment
        )
        if conventional
        else []
    )
    return findings + _attribution_findings(attributed)
