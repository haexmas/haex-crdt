"""Python source for the ``inline-tests`` rule of ``check.py``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import io
import re
import tokenize


# A format spec in which a quote is text: a quote as the fill character, or a date format.
# The last lookahead leaves the date format one length to match, not every shorter one too.
_SPEC = rb"""(?:['"](?=[<>=^][^'"}\n]*\})|%[^{}\n]*(?![^{}\n]))"""


def _plain(mark: bytes) -> bytes:
    """A string between three ``mark`` or one, as it stands in a replacement field."""
    return (
        rb"%(m)s{3}(?:\\[\s\S]|[^%(m)s\\]|%(m)s(?!%(m)s{2}))*%(m)s{3}"
        rb"|%(m)s(?!%(m)s{2})(?:\\(?:\r\n|[\s\S])|[^%(m)s\\\n])*%(m)s"
    ) % {b"m": mark}


def _field(excluded: bytes) -> bytes:
    """A replacement field with up to three levels of braces nested in it.

    Since Python 3.12 the quotes in it do not close the string around it. A character of
    ``excluded`` may stand only in a string of the field.
    """
    strings = rb"%s|%s" % (_plain(b"'"), _plain(b'"'))
    part = rb"""[^{}:'"%s]|:%s|:(?!%s)|%s""" % (excluded, _SPEC, _SPEC, strings)
    inside = rb"(?:%s)*" % part
    for _ in range(3):
        inside = rb"(?:%s|\{%s\})*" % (part, inside)
    return rb"\{(?!\{)%s\}" % inside


def _formatted(mark: bytes, *, triple: bool) -> bytes:
    """An f-string or t-string between three ``mark`` or one.

    No two alternatives match the same text: otherwise an unterminated string would make
    the scan try every way to split it.
    """
    quote = mark * 3 if triple else rb"%s(?!%s{2})" % (mark, mark)
    end = mark * 3 if triple else mark
    text = rb"[^\\{%s]|%s(?!%s{2})" % (mark, mark, mark) if triple else rb"[^\\{\n%s]" % mark
    # A backslash before a brace is text: the brace still opens a field.
    escape = rb"\\(?:\r\n|[^{\r]|\r(?!\n)|(?=\{))"
    body = rb"\{\{|%s|%s|%s" % (_field(b"" if triple else rb"\n"), escape, text)
    return rb"(?<!\w)(?:[fFtT][rR]?|[rR][fFtT])%s(?:%s)*%s" % (quote, body, end)


# Comments and string literals: test code quoted in one is not test code. A formatted
# string whose fields do not pair up is read like any other string.
_PY_NOT_CODE = re.compile(
    b"|".join(
        [
            rb"#[^\n]*",
            _formatted(b'"', triple=True),
            _formatted(b"'", triple=True),
            _formatted(b'"', triple=False),
            _formatted(b"'", triple=False),
            rb'''"""[^"\\]*(?:(?:\\[\s\S]|"(?!""))[^"\\]*)*"""''',
            rb"""'''[^'\\]*(?:(?:\\[\s\S]|'(?!''))[^'\\]*)*'''""",
            rb'''"[^"\\\n]*(?:\\(?:\r\n|[\s\S])[^"\\\n]*)*"''',
            rb"""'[^'\\\n]*(?:\\(?:\r\n|[\s\S])[^'\\\n]*)*'""",
        ]
    )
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
