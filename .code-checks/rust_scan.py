"""Rust source scanning for the repository's structural code checks."""

from __future__ import annotations

import re


_RUST_GAP = r"(?:\s|//[^\n]*(?![^\n])|/\*(?:[^*]|\*(?!/))*\*/)*"
_INLINE_TEST = re.compile(
    (
        rf"#\[cfg\(test\)\]{_RUST_GAP}(?:#\[[^\]]*\]{_RUST_GAP})*"
        r"(?:pub(?:\([^)]*\))?\s+)?(?:mod\s+\w+\s*\{"
        r"|(?:(?:default|async|unsafe|extern(?:\s*\"[^\"]*\")?)\s+)*"
        r"(?:fn|impl|const|static|struct|enum|union|type|trait)\b)"
    ).encode(),
    re.MULTILINE,
)


def rust_inline_tests(data: bytes) -> re.Match[bytes] | None:
    """Find test-only Rust items without interpreting comments as attributes."""
    masked = bytearray(data)
    index = 0
    while index < len(data):
        if data[index:index + 2] == b"//":
            start = index
            newline = data.find(b"\n", index + 2)
            index = len(data) if newline < 0 else newline
            end = index
        elif data[index:index + 2] == b"/*":
            start = index
            depth = 1
            index += 2
            while index < len(data) and depth:
                if data[index:index + 2] == b"/*":
                    depth += 1
                    index += 2
                elif data[index:index + 2] == b"*/":
                    depth -= 1
                    index += 2
                else:
                    index += 1
            end = index
        else:
            index += 1
            continue
        for offset in range(start, end):
            if masked[offset] not in (ord("\n"), ord("\r")):
                masked[offset] = ord(" ")
    return _INLINE_TEST.search(bytes(masked))
