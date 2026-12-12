"""Commit-message rules of ``check.py``: ``agent-attribution`` and ``commit-format``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import re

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
_AGENT_EMAIL = re.compile(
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
# Git prefixes the verbose-commit scissors line with core.commentChar.
_SCISSORS = re.compile(r"(?m)^. ------------------------ >8 ------------------------[ \t]*$")

# Conventional Commits v1.0.0 with the standard types: ``type(scope)!: description``.
_HEADER = re.compile(
    r"(?:feat|fix|chore|docs|refactor|test|perf|build|ci|style|revert)"
    r"(?:\([^()\s][^()]*\))?!?: \S.*"
)
# ``git commit --fixup/--squash``: folded into their target by ``rebase --autosquash``.
_AUTOSQUASH = re.compile(r"(?:fixup|squash|amend)! ")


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


def _format_findings(message: str, *, autosquash: bool, stored: bool) -> list[str]:
    """The header of a commit message, as a finding when it is not a Conventional Commit."""
    if stored:
        # A stored message is what Git kept: its first line is the header, even a `#` line
        # (`git commit -m` keeps comment lines).
        header = next((line for line in message.splitlines() if line.strip()), "")
    else:
        # Git drops comment lines after the hook ran; the header is the first line it keeps.
        header = next(
            (line for line in message.splitlines() if line.strip() and not line.startswith("#")),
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
    message: str, *, conventional: bool, autosquash: bool, stored: bool = False
) -> list[str]:
    """Findings for one commit message.

    ``autosquash`` lets ``fixup!``/``squash!``/``amend!`` headers pass: fine for
    a commit being made, not for one about to land.

    ``stored`` marks a message read back from Git (``--commits``). It is checked
    whole: Git keeps a scissors line and comment lines given with ``-m``, so
    neither the cut below the scissors nor the skipping of ``#`` lines, which
    only the cleanup of an edited message does, applies to it.
    """
    if not stored:
        message = _SCISSORS.split(message, maxsplit=1)[0]
    findings = (
        _format_findings(message, autosquash=autosquash, stored=stored) if conventional else []
    )
    return findings + _attribution_findings(message)
