"""Python source for the ``inline-tests`` rule of ``check.py``.

Delivered by the ``com.github.haexmas.atoms.code-checks`` molecule next to
``check.py``; do not edit this copy, the next ``spaex install`` overwrites it.
"""

from __future__ import annotations

import io
import re
import tokenize

# The parts of an f-string (Python 3.12) and a t-string (3.14); older versions read a
# formatted string as one STRING token.
_OPENS = {getattr(tokenize, name, None) for name in ("FSTRING_START", "TSTRING_START")} - {None}
_CLOSES = {getattr(tokenize, name, None) for name in ("FSTRING_END", "TSTRING_END")} - {None}


def _decode(data: bytes) -> str:
    """``data`` as text, in the encoding its coding line names."""
    try:
        encoding, _ = tokenize.detect_encoding(io.BytesIO(data).readline)
        return data.decode(encoding, "replace")
    except (SyntaxError, LookupError, ValueError):
        return data.decode("utf-8", "replace")  # Python would not run this file either


def _literal_spans(text: str):
    """Start and end, as (row, column), of every comment and string, f-strings as a whole.

    Ends early where Python's own tokenizer cannot read on: what follows stays visible,
    so test code there is reported rather than missed.
    """
    depth, opened = 0, (1, 0)
    try:
        for token in tokenize.generate_tokens(io.StringIO(text).readline):
            if token.type in _OPENS:
                if not depth:
                    opened = token.start
                depth += 1
            elif token.type in _CLOSES:
                depth -= 1
                if not depth:
                    yield opened, token.end
            elif not depth and token.type in (tokenize.COMMENT, tokenize.STRING):
                yield token.start, token.end
    except (tokenize.TokenError, SyntaxError, ValueError):
        return


def blank_literals(data: bytes) -> bytes:
    """``data`` in UTF-8 without comment and literal contents; every newline stays in place."""
    text = _decode(data)
    starts = [0, *(found.end() for found in re.finditer("\n", text))]
    pieces, done = [], 0
    for (first, start), (last, end) in _literal_spans(text):
        left, right = starts[first - 1] + start, starts[last - 1] + end
        pieces += [text[done:left], re.sub(r"[^\n]", " ", text[left:right])]
        done = right
    return "".join([*pieces, text[done:]]).encode()
