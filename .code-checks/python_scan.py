"""Python source for the ``inline-tests`` rule of ``check.py``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import io
import re
import tokenize

# A replacement field of an f-string or t-string, with one level of fields nested in it:
# since Python 3.12 the quotes in it do not close the string.
_FIELD = rb"\{\{|\{(?:[^{}]|\{[^{}]*\})*\}"
# Comments and string literals: test code quoted in one is not test code. A formatted
# string whose fields do not pair up is read like any other string.
_PY_NOT_CODE = re.compile(
    rb"#[^\n]*"
    rb'''|(?<!\w)(?:[fFtT][rR]?|[rR][fFtT])"""(?:%(field)s|\\[\s\S]|[^"\\{]|"(?!""))*"""'''
    rb"""|(?<!\w)(?:[fFtT][rR]?|[rR][fFtT])'''(?:%(field)s|\\[\s\S]|[^'\\{]|'(?!''))*'''"""
    rb'''|"""[^"\\]*(?:(?:\\[\s\S]|"(?!""))[^"\\]*)*"""'''
    rb"""|'''[^'\\]*(?:(?:\\[\s\S]|'(?!''))[^'\\]*)*'''"""
    rb'''|"[^"\\\n]*(?:\\(?:\r\n|[\s\S])[^"\\\n]*)*"'''
    rb"""|'[^'\\\n]*(?:\\(?:\r\n|[\s\S])[^'\\\n]*)*'"""
    % {b"field": _FIELD}
)


def _as_utf8(data: bytes) -> bytes:
    """``data`` in UTF-8: in another encoding a byte of a character can read as a backslash."""
    try:
        encoding, _ = tokenize.detect_encoding(io.BytesIO(data).readline)
        return data if encoding == "utf-8" else data.decode(encoding, "replace").encode()
    except (SyntaxError, LookupError, ValueError):
        return data  # an unreadable coding line: Python would not run this file either


def blank_literals(data: bytes) -> bytes:
    """``data`` without comment and literal contents; every newline stays in place."""
    return _PY_NOT_CODE.sub(lambda match: re.sub(rb"[^\n]", b" ", match[0]), _as_utf8(data))
