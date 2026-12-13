"""Rust source scanning for the ``inline-tests`` rule of ``check.py``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule; do not
edit this copy, the next ``spaex install`` overwrites it.

``#[cfg(test)]`` is looked for in code only. Comments (nested block comments
included) and the text of string, byte-string, C-string, raw-string and
character literals are blanked first, so an example in a doc comment or a
string never counts, and a ``/*`` inside a string never hides code after it.
"""

from __future__ import annotations

import re

# The next place where something that is not code may start. A raw string is
# ``r``, ``br`` or ``cr``, any number of ``#`` and a quote; an ``r`` that ends
# an identifier (``for"``) does not start one.
_OPENING = re.compile(rb"//|/\*|'|\"|(?<![A-Za-z0-9_])(?:br|cr|r)(#*)\"")
# A character literal; ``'a`` without a closing quote is a lifetime.
_CHAR = re.compile(
    rb"'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\}|[^\n])|[^\\'\n]|[\xc2-\xf4][\x80-\xbf]*)'"
)
_STRING_END = re.compile(rb"\\.|\"", re.DOTALL)
_BLOCK_COMMENT = re.compile(rb"/\*|\*/")
_INLINE_TEST = re.compile(
    rb"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*"
    rb"(?:pub(?:\([^)]*\))?\s+)?(?:mod\s+\w+\s*\{"
    rb"|(?:(?:default|async|unsafe|extern(?:\s*\"[^\"]*\")?)\s+)*"
    rb"(?:fn|impl|const|static|struct|enum|union|type|trait)\b)"
)


def _end_of_string(data: bytes, start: int) -> int:
    """Index after the closing quote of a string whose body begins at ``start``."""
    index = start
    while True:
        found = _STRING_END.search(data, index)
        if found is None:
            return len(data)
        if found.group() == b'"':
            return found.end()
        index = found.end()


def _end_of_block_comment(data: bytes, start: int) -> int:
    """Index after the ``*/`` closing a block comment whose body begins at ``start``."""
    depth, index = 1, start
    while depth:
        found = _BLOCK_COMMENT.search(data, index)
        if found is None:
            return len(data)
        depth += 1 if found.group() == b"/*" else -1
        index = found.end()
    return index


def _end_of_literal(data: bytes, found: re.Match[bytes]) -> int | None:
    """Index where the comment or literal opened by ``found`` ends, or ``None`` for code."""
    opening, start = found.group(), found.end()
    if opening == b"//":
        newline = data.find(b"\n", start)
        return len(data) if newline < 0 else newline
    if opening == b"/*":
        return _end_of_block_comment(data, start)
    if opening == b"'":
        literal = _CHAR.match(data, found.start())
        return literal.end() if literal else None
    if opening == b'"':
        return _end_of_string(data, start)
    close = data.find(b'"' + found.group(1), start)
    return len(data) if close < 0 else close + 1 + len(found.group(1))


def mask_comments_and_literals(data: bytes) -> bytes:
    """``data`` with comments and literals blanked; length and line breaks stay."""
    masked = bytearray(data)
    index = 0
    while (found := _OPENING.search(data, index)) is not None:
        end = _end_of_literal(data, found)
        if end is None:
            index = found.end()
            continue
        for offset in range(found.start(), end):
            if masked[offset] not in b"\r\n":
                masked[offset] = 0x20
        index = end
    return bytes(masked)


def rust_inline_tests(data: bytes) -> re.Match[bytes] | None:
    """First test-only item in the code of a Rust file, ``None`` if there is none."""
    return _INLINE_TEST.search(mask_comments_and_literals(data))
