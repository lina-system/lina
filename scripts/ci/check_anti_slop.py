#!/usr/bin/env python3
"""Catch recurring test and TypeScript/Rust anti-slop patterns.

    python3 scripts/ci/check_anti_slop.py [--root <dir>] [--strict]

Two-tier severity:
- error: patterns with zero honest counter-examples (fail CI).
- warn: judgment calls emitted as GitHub Actions warnings (fail only under --strict).
"""

from __future__ import annotations

import argparse
import re
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

Severity = Literal["error", "warn"]
Scope = Literal["ts_test", "ts_prod", "rust_test", "rust_prod"]


@dataclass(frozen=True)
class Rule:
    id: str
    severity: Severity
    scope: Scope
    pattern: re.Pattern[str]
    message: str
    allow_comment: re.Pattern[str] | None = None


@dataclass(frozen=True)
class Finding:
    rule_id: str
    severity: Severity
    path: str
    line: int
    message: str
    snippet: str


_SKIP_REASON = re.compile(r"(?:^|\s)//.*(?:#\d+|\breason:|\bTODO\b)", re.IGNORECASE)


def _test_modifier(name: str) -> re.Pattern[str]:
    """Match `test.<name>` anywhere in a modifier chain: `test.only(`, `test.only.each(...)(`, `test.concurrent.only(`."""
    return re.compile(
        rf"(?<![\w$.])(?:it|test|describe|suite)(?:\s*\.\s*[A-Za-z_$][\w$]*)*?\s*\.\s*{name}(?![\w$])"
    )


RULES: tuple[Rule, ...] = (
    Rule(
        id="focused-test",
        severity="error",
        scope="ts_test",
        pattern=_test_modifier("only"),
        message="focused test (.only) skips the rest of the suite; remove .only",
    ),
    Rule(
        id="snapshot-test",
        severity="error",
        scope="ts_test",
        pattern=re.compile(r"\bto(?:Match|ThrowErrorMatching)\w*Snapshot\s*\("),  # the matchers, not toDomainSnapshot(model)
        message="snapshot assertions are change-detectors; assert observable behavior instead",
    ),
    Rule(
        id="rust-ignored-test",
        severity="error",
        scope="rust_test",
        pattern=re.compile(r"#\s*\[\s*ignore\b"),
        message="ignored Rust test (cargo_test_parallel.py fails on ignored tests); fix or delete it",
    ),
    Rule(
        id="rust-prod-stub",
        severity="error",
        scope="rust_prod",
        pattern=re.compile(r"(?<![\w.])(?:todo|unimplemented)\s*!\s*[\(\[\{]"),
        message="production Rust stub (todo!/unimplemented!); implement it or return an explicit error",
    ),
    Rule(
        id="sleep-in-test",
        severity="warn",
        scope="ts_test",
        pattern=re.compile(r"new\s+Promise\s*\([^\n;]*?\bsetTimeout\b|\bBun\.sleep\s*\("),
        message="sleep/timer wait in test; prefer fake timers, waitFor, or an explicit signal",
    ),
    Rule(
        id="unannotated-skip",
        severity="warn",
        scope="ts_test",
        pattern=_test_modifier("skip"),
        message="skipped test without a reason; add a // comment with #<issue>, reason:, or TODO",
        allow_comment=_SKIP_REASON,
    ),
    Rule(
        id="broad-module-mock",
        severity="warn",
        scope="ts_test",
        pattern=re.compile(r"\b(?:vi|jest|mock)\.(?:mock|module)\s*\("),
        message="broad module mock; prefer fake or seam injection to test behavior contracts",
    ),
    Rule(
        id="empty-catch",
        severity="warn",
        scope="ts_prod",
        pattern=re.compile(r"\bcatch\s*(?:\([^)]*\))?\s*\{\s*\}"),
        message="empty catch block swallows errors; handle the error or add a comment explaining why",
    ),
    Rule(
        id="unsafe-any-cast",
        severity="warn",
        scope="ts_prod",
        pattern=re.compile(r"\bas\s+any\b"),
        message="unsafe 'as any' cast bypasses type checking; narrow or use 'as unknown as T'",
    ),
)

_TS_EXTS = (".ts", ".tsx")
_TS_TEST_EXTS = (".test.ts", ".test.tsx")
_SKIP_DIRS = frozenset({"node_modules", "target", "dist"})


def _is_ts_test(name: str) -> bool:
    return name.endswith(_TS_TEST_EXTS)


def _has_skipped_dir(parts: tuple[str, ...]) -> bool:
    return any(part in _SKIP_DIRS for part in parts)


def _is_rust_prod(rel: Path) -> bool:
    parts = rel.parts
    if len(parts) >= 3 and parts[0] in ("core", "storage", "cognition-engine") and parts[1] == "src":
        rest = parts[2:-1]
    elif len(parts) >= 4 and parts[2] == "src" and (
        parts[:2] in (("tests", "mock-gateway"), ("services", "node"), ("services", "telegram"))
        or (parts[0] in ("crates", "apps") and parts[1].startswith("lina-"))
    ):
        rest = parts[3:-1]
    else:
        return False
    name = rel.name
    if name == "tests.rs" or name.endswith(("_test.rs", "_tests.rs")):
        return False
    return "tests" not in rest


def collect_files(root: Path) -> dict[Scope, list[Path]]:
    """Collect scoped files under root in deterministic POSIX-path order."""
    scoped: dict[Scope, list[Path]] = {
        "ts_test": [],
        "ts_prod": [],
        "rust_test": [],
        "rust_prod": [],
    }

    for app_src in (root / "apps" / "web" / "src", root / "apps" / "client" / "src", root / "apps" / "glasses" / "src"):
        if not app_src.is_dir():
            continue
        for path in app_src.rglob("*"):
            if path.is_symlink() or not path.is_file():
                continue
            rel = path.relative_to(root)
            if _has_skipped_dir(rel.parts):
                continue
            if _is_ts_test(path.name):
                scoped["ts_test"].append(path)
            elif path.suffix in _TS_EXTS and ".test." not in path.name:
                if rel.parts[:4] in (("apps", "client", "src", "api"), ("apps", "web", "src", "kit")):
                    continue
                scoped["ts_prod"].append(path)

    app_tests = root / "apps" / "web" / "tests"
    if app_tests.is_dir():
        for path in app_tests.rglob("*"):
            if path.is_symlink() or not path.is_file():
                continue
            rel = path.relative_to(root)
            if not _has_skipped_dir(rel.parts) and _is_ts_test(path.name):
                scoped["ts_test"].append(path)

    engine_lina = root / "agent-runtime" / "lina"
    if engine_lina.is_dir():
        for path in engine_lina.rglob("*"):
            if path.is_symlink() or not path.is_file():
                continue
            rel = path.relative_to(root)
            if _has_skipped_dir(rel.parts):
                continue
            in_engine_test = rel.parts[:3] == ("agent-runtime", "lina", "test")
            if in_engine_test:
                if _is_ts_test(path.name):
                    scoped["ts_test"].append(path)
            elif path.suffix in _TS_EXTS and ".test." not in path.name:
                scoped["ts_prod"].append(path)

    for rs_root in (
        root / "core", root / "storage", root / "cognition-engine", root / "services" / "node",
        root / "services" / "telegram", root / "tests" / "mock-gateway",
        *root.glob("crates/lina-*"), *root.glob("apps/lina-*"),
    ):
        if not rs_root.is_dir():
            continue
        for path in rs_root.rglob("*.rs"):
            if path.is_symlink() or not path.is_file():
                continue
            rel = path.relative_to(root)
            if _has_skipped_dir(rel.parts):
                continue
            scoped["rust_test"].append(path)
            if _is_rust_prod(rel):
                scoped["rust_prod"].append(path)

    for scope in scoped:
        scoped[scope].sort(key=lambda p: p.relative_to(root).as_posix())
    return scoped


def _consume_rust_raw_string(text: str, start: int, out: list[str]) -> int | None:
    n = len(text)
    prefix_end = start
    if text[prefix_end] in ("b", "c") and prefix_end + 1 < n and text[prefix_end + 1] == "r":
        prefix_end += 1
    if text[prefix_end] != "r":
        return None
    j = prefix_end + 1
    while j < n and text[j] == "#":
        j += 1
    if j >= n or text[j] != '"':
        return None
    closing = '"' + "#" * (j - (prefix_end + 1))
    out.append('""')
    i = j + 1
    while i < n:
        if text.startswith(closing, i):
            return i + len(closing)
        if text[i] == "\n":
            out.append("\n")
        i += 1
    return i


_RUST_CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'")


def _consume_rust_char_literal(text: str, start: int, out: list[str]) -> int | None:
    match = _RUST_CHAR_LITERAL.match(text, start)
    if match is None:
        return None
    out.append("''")
    return match.end()


# A `/` after one of these words starts a regex literal; after any other word it divides.
_REGEX_AFTER_WORD = frozenset({
    "await", "case", "delete", "do", "else", "extends", "in", "instanceof",
    "new", "of", "return", "throw", "typeof", "void", "yield",
})
_TS_WORD = re.compile(r"[\w$]+")
_TS_REGEX_FLAGS = re.compile(r"[A-Za-z]*")


def _strip_ts_comment(text: str, i: int, out: list[str]) -> int | None:
    if text.startswith("//", i):
        out.append("//")
        end = text.find("\n", i)
        return len(text) if end < 0 else end
    if text.startswith("/*", i):
        out.append("/**/")
        end = text.find("*/", i + 2)
        stop = len(text) if end < 0 else end + 2
        out.append("\n" * text.count("\n", i, stop))
        return stop
    return None


def _strip_ts_quoted(text: str, i: int, out: list[str]) -> int:
    quote = text[i]
    out.append(quote)
    i += 1
    while i < len(text):
        c = text[i]
        if c == "\\":
            if text.startswith("\n", i + 1):
                out.append("\n")
            i += 2
        elif c == quote:
            out.append(quote)
            return i + 1
        elif c == "\n":
            out.append("\n")
            return i + 1
        else:
            i += 1
    return i


def _strip_ts_template(text: str, i: int, out: list[str]) -> tuple[int, bool]:
    """Blank template text from i; stop after the closing backtick (False) or after `${` (True)."""
    while i < len(text):
        c = text[i]
        if c == "\\":
            if text.startswith("\n", i + 1):
                out.append("\n")
            i += 2
        elif c == "`":
            out.append("`")
            return i + 1, False
        elif text.startswith("${", i):
            out.append("${")
            return i + 2, True
        else:
            if c == "\n":
                out.append("\n")
            i += 1
    return i, False


def _strip_ts_regex(text: str, i: int, out: list[str]) -> int | None:
    """Blank the regex literal starting at the `/` at i; None when no literal closes on this line."""
    j = i + 1
    in_class = False
    while j < len(text):
        c = text[j]
        if c == "\n" or (c == "\\" and text.startswith("\n", j + 1)):
            return None
        if c == "\\":
            j += 2
            continue
        if in_class:
            in_class = c != "]"
        elif c == "[":
            in_class = True
        elif c == "/":
            out.append("/_/")
            flags = _TS_REGEX_FLAGS.match(text, j + 1)
            return flags.end() if flags else j + 1
        j += 1
    return None


def _regex_allowed(prev: str, text: str, i: int) -> bool:
    """Decide whether a `/` at i starts a regex literal from the token before it."""
    if prev.startswith("word:"):
        return prev[5:] in _REGEX_AFTER_WORD
    if prev in ("value", ")", "]"):
        return False
    if prev == "}":
        return not text.startswith("/>", i)  # `{expr} />` closes a JSX element
    return prev != "<"  # `</tag>` closes a JSX element


_JSX_OPEN = re.compile(  # `<T,>` and `<T extends U>` are generics, not elements
    r"<(?:(?=>)|(?![\w$.:-]+\s*,)(?![\w$.:-]+\s+extends\b)[A-Za-z_$][\w$.:-]*)"
)
_JSX_CLOSE = re.compile(r"</\s*[A-Za-z_$]?[\w$.:-]*\s*>")
_JSX_ATTR_WORD = re.compile(r"[\w$:.-]+")


class _JsxMismatch(Exception):
    """The `<` the lexer took for JSX was not JSX (a generic, a comparison): lex the file without JSX."""


def _jsx_allowed(prev: str) -> bool:
    """Decide whether a `<` at the current position can open a JSX element from the token before it."""
    if prev.startswith("word:"):
        return prev[5:] in _REGEX_AFTER_WORD
    return prev not in ("value", ")", "]", "}")


def _strip_jsx_children(text: str, i: int, stack: list[str], out: list[str]) -> tuple[int, bool]:
    """Blank JSX text from i up to the next `<` or `{`; return the new index and whether an element closed."""
    start = i
    while i < len(text) and text[i] not in "<{":
        i += 1
    out.append("\n" * text.count("\n", start, i))
    if i == len(text):
        raise _JsxMismatch
    if text[i] == "{":
        stack.append("child")
        out.append("{")
        return i + 1, False
    closing = _JSX_CLOSE.match(text, i)
    if closing is not None:
        stack.pop()
        out.append("</>")
        return closing.end(), True
    opening = _JSX_OPEN.match(text, i)
    if opening is None:
        raise _JsxMismatch
    stack.append("tag")
    out.append(opening.group())
    return opening.end(), False


def _strip_jsx_tag(text: str, i: int, stack: list[str], out: list[str]) -> tuple[int, bool]:
    """Lex inside an opening tag; return the new index and whether the element closed (`/>`)."""
    ch = text[i]
    if ch.isspace():
        out.append(ch)
        return i + 1, False
    if text.startswith("/>", i):
        stack.pop()
        out.append("/>")
        return i + 2, True
    if ch == ">":
        stack[-1] = "children"
        out.append(ch)
        return i + 1, False
    if ch == "{":
        stack.append("attr")
        out.append(ch)
        return i + 1, False
    if ch in ("'", '"'):
        end = text.find(ch, i + 1)
        if end < 0:
            raise _JsxMismatch
        out.append(ch + "\n" * text.count("\n", i, end) + ch)
        return end + 1, False
    word = _JSX_ATTR_WORD.match(text, i)
    if word is not None:
        out.append(word.group())
        return word.end(), False
    if ch == "=":
        out.append(ch)
        return i + 1, False
    raise _JsxMismatch


def _strip_ts(text: str, *, jsx: bool) -> str:
    """Lex TypeScript: keep code and the code inside `${...}` and JSX `{...}`; blank comments, strings, templates, regexes, JSX text.

    With jsx, a `<` in expression position opens an element; raises _JsxMismatch when it was not one.
    """
    out: list[str] = []
    # "tpl" is a `${` that returns to template text at its `}`; "brace" is a plain `{`.
    # "tag", "children", "attr" and "child" are JSX: inside an opening tag, in element text,
    # and in a `{...}` of a tag or of element text.
    stack: list[str] = []
    prev = ""
    i = 0
    n = len(text)
    if text.startswith("#!"):
        out.append("//")
        i = text.find("\n") if "\n" in text else n
    while i < n:
        mode = stack[-1] if stack else ""
        if mode in ("tag", "children"):
            step = _strip_jsx_tag if mode == "tag" else _strip_jsx_children
            i, closed = step(text, i, stack, out)
            if closed:
                prev = "value"
            elif stack[-1] in ("attr", "child"):
                prev = "{"
            continue
        ch = text[i]
        if ch.isspace():
            out.append(ch)
            i += 1
            continue
        after_comment = _strip_ts_comment(text, i, out)
        if after_comment is not None:
            i = after_comment
            continue
        if ch in ("'", '"'):
            i = _strip_ts_quoted(text, i, out)
            prev = "value"
            continue
        if ch == "`" or (ch == "}" and mode == "tpl"):
            if ch == "}":
                stack.pop()
            out.append(ch)
            i, opened = _strip_ts_template(text, i + 1, out)
            if opened:
                stack.append("tpl")
            prev = "{" if opened else "value"
            continue
        if ch == "/" and _regex_allowed(prev, text, i):
            after_regex = _strip_ts_regex(text, i, out)
            if after_regex is not None:
                i = after_regex
                prev = "value"
                continue
        if ch == "<" and jsx and _jsx_allowed(prev):
            opening = _JSX_OPEN.match(text, i)
            if opening is not None:
                stack.append("tag")
                out.append(opening.group())
                i = opening.end()
                continue
        word = _TS_WORD.match(text, i)
        if word:
            out.append(word.group())
            prev = "word:" + word.group()
            i = word.end()
            continue
        if ch == "{":
            stack.append("brace")
        elif ch == "}" and stack:
            stack.pop()
        out.append(ch)
        prev = ch
        i += 1
    if any(mode in ("tag", "children", "attr", "child") for mode in stack):
        raise _JsxMismatch
    return "".join(out)


def _strip_rust(text: str) -> str:
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""

        if ch == "/" and nxt == "/":
            out.append("//")
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue

        if ch == "/" and nxt == "*":
            out.append("/**/")
            i += 2
            depth = 1
            while i < n and depth > 0:
                if text[i] == "\n":
                    out.append("\n")
                    i += 1
                elif text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue

        if ch in ("r", "b", "c"):
            next_idx = _consume_rust_raw_string(text, i, out)
            if next_idx is not None:
                i = next_idx
                continue

        if ch == "'":
            next_idx = _consume_rust_char_literal(text, i, out)
            if next_idx is not None:
                i = next_idx
                continue

        if ch == '"':
            out.append(ch)
            i += 1
            while i < n:
                c = text[i]
                if c == "\\" and i + 1 < n:
                    if text[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if c == '"':
                    out.append(c)
                    i += 1
                    break
                if c == "\n":
                    out.append("\n")
                i += 1
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def strip_code(text: str, *, rust: bool, jsx: bool = False) -> str:
    """Blank comment bodies and string, template, regex and JSX text contents, keeping every newline.

    Line comments become ``//`` and block comments become ``/**/`` so a documented empty catch
    (``catch { /* ok */ }`` or ``catch {\\n  // ok\\n}``) is not treated as an empty catch block,
    while patterns mentioned inside comments or literals do not false-positive.
    """
    if rust:
        return _strip_rust(text)
    if jsx:
        try:
            return _strip_ts(text, jsx=True)
        except _JsxMismatch:
            pass
    return _strip_ts(text, jsx=False)


def _has_allow_comment(raw_lines: list[str], line_no: int, pattern: re.Pattern[str]) -> bool:
    for idx in (line_no - 1, line_no - 2):
        if 0 <= idx < len(raw_lines) and pattern.search(raw_lines[idx]):
            return True
    return False


_RUST_INNER_CFG_TEST = re.compile(
    r"#!\s*\[\s*(?:"
    r"cfg\s*\(\s*test\s*\)"
    r"|cfg\s*\(\s*all\s*\([^)]*\btest\b[^)]*\)\s*\)"
    r")\s*\]"
)
_RUST_TEST_ATTR = re.compile(
    r"#\s*\[\s*(?:"
    r"cfg\s*\(\s*test\s*\)"
    r"|cfg\s*\(\s*all\s*\([^)]*\btest\b[^)]*\)\s*\)"
    r"|(?:[A-Za-z_]\w*\s*::\s*)*test(?:\s*\([^)]*\))?"
    r")\s*\]"
)


def _skip_rust_item_prefix(code: str, j: int) -> int:
    n = len(code)
    while j < n:
        if code[j].isspace():
            j += 1
        elif code.startswith("//", j):
            j += 2
        elif code.startswith("/**/", j):
            j += 4
        elif code[j] == "#":
            k = j + 1
            while k < n and code[k].isspace():
                k += 1
            if k < n and code[k] == "[":
                depth = 1
                k += 1
                while k < n and depth > 0:
                    if code[k] == "[":
                        depth += 1
                    elif code[k] == "]":
                        depth -= 1
                    k += 1
                j = k
            else:
                break
        else:
            break
    return j


_RUST_ITEM_HEAD = re.compile(
    r"(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:default\s+)?"
    r"(?:unsafe\s+)?"
    r"(?:async\s+)?"
    r"(?:const\s+)?"
    r"(?:extern(?:\s+\"[^\"]*\")?\s+)?"
    r"(?:(?:fn|struct|enum|union|trait|impl|mod|type|static|use)\b|macro_rules\s*!)"
)


def _rust_item_end(code: str, start: int) -> int:
    j = _skip_rust_item_prefix(code, start)
    n = len(code)
    is_item = _RUST_ITEM_HEAD.match(code, j) is not None
    brace = 0
    paren = 0
    bracket = 0
    angle = 0
    while j < n:
        if not is_item:
            two = code[j : j + 2]
            if two == "=>":
                if brace == 0 and paren == 0 and bracket == 0:
                    angle = 0
                j += 2
                continue
            if two in ("->", "<=", ">=", "<<", ">>"):
                j += 2
                continue
        ch = code[j]
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren == 0:
                if not is_item and brace == 0 and bracket == 0:
                    return j
            else:
                paren -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket == 0:
                if not is_item and brace == 0 and paren == 0:
                    return j
            else:
                bracket -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            if brace == 0:
                return j
            brace -= 1
            if brace == 0 and paren == 0 and bracket == 0:
                end = j + 1
                if not is_item:
                    k = end
                    while k < n and code[k].isspace():
                        k += 1
                    if k < n and code[k] == ",":
                        return k + 1
                return end
        elif ch == ";" and brace == 0 and paren == 0 and bracket == 0:
            return j + 1
        elif not is_item and brace == 0 and paren == 0 and bracket == 0:
            if ch == "<":
                angle += 1
            elif ch == ">" and angle > 0:
                angle -= 1
            elif ch == "," and angle == 0:
                return j + 1
        j += 1
    return n


def _enclosing_brace_span(code: str, offset: int) -> tuple[int, int] | None:
    """Return the `(open, close_end)` span of the innermost `{ ... }` enclosing offset, or None at top level."""
    open_braces: list[int] = []
    for idx in range(offset):
        ch = code[idx]
        if ch == "{":
            open_braces.append(idx)
        elif ch == "}" and open_braces:
            open_braces.pop()
    if not open_braces:
        return None
    open_idx = open_braces[-1]
    depth = 1
    idx = open_idx + 1
    n = len(code)
    while idx < n and depth > 0:
        ch = code[idx]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        idx += 1
    return open_idx, idx


def _blank_spans(code: str, spans: list[tuple[int, int]]) -> str:
    if not spans:
        return code
    spans.sort()
    merged: list[tuple[int, int]] = []
    for start, end in spans:
        if merged and start <= merged[-1][1]:
            merged[-1] = (merged[-1][0], max(merged[-1][1], end))
        else:
            merged.append((start, end))
    out: list[str] = []
    pos = 0
    for start, end in merged:
        out.append(code[pos:start])
        out.append("\n" * code.count("\n", start, end))
        pos = end
    out.append(code[pos:])
    return "".join(out)


def _strip_rust_test_items(stripped: str) -> str:
    """Blank test-only Rust items while preserving newlines so production code after them is still scanned."""
    inner_spans: list[tuple[int, int]] = []
    for match in _RUST_INNER_CFG_TEST.finditer(stripped):
        span = _enclosing_brace_span(stripped, match.start())
        if span is None:
            return "\n" * stripped.count("\n")
        inner_spans.append(span)
    stripped = _blank_spans(stripped, inner_spans)

    out: list[str] = []
    pos = 0
    while True:
        match = _RUST_TEST_ATTR.search(stripped, pos)
        if match is None:
            out.append(stripped[pos:])
            break
        out.append(stripped[pos : match.start()])
        end = _rust_item_end(stripped, match.end())
        out.append("\n" * stripped.count("\n", match.start(), end))
        pos = end
    return "".join(out)


def scan_text(
    text: str,
    rel_path: str,
    scope: Scope,
    rules: Sequence[Rule] = RULES,
) -> list[Finding]:
    """Scan one file's text against all rules matching scope."""
    scope_rules = [r for r in rules if r.scope == scope]
    if not scope_rules:
        return []

    raw_lines = text.splitlines()
    stripped = strip_code(
        text,
        rust=(scope in ("rust_test", "rust_prod")),
        jsx=rel_path.endswith(".tsx"),
    )
    if scope == "rust_prod":
        stripped = _strip_rust_test_items(stripped)
    findings: list[Finding] = []

    for rule in scope_rules:
        for match in rule.pattern.finditer(stripped):
            line_no = stripped.count("\n", 0, match.start()) + 1
            if rule.allow_comment and _has_allow_comment(raw_lines, line_no, rule.allow_comment):
                continue
            snippet = raw_lines[line_no - 1].strip() if line_no <= len(raw_lines) else ""
            findings.append(
                Finding(
                    rule_id=rule.id,
                    severity=rule.severity,
                    path=rel_path,
                    line=line_no,
                    message=rule.message,
                    snippet=snippet,
                )
            )

    findings.sort(key=lambda f: (f.path, f.line, f.rule_id))
    return findings


def check(root: Path, rules: Sequence[Rule] = RULES) -> tuple[int, list[Finding]]:
    """Scan all scoped files under root and return (files_scanned, findings)."""
    scoped = collect_files(root)
    findings: list[Finding] = []
    text_cache: dict[Path, str] = {}

    for scope, paths in scoped.items():
        for path in paths:
            text = text_cache.get(path)
            if text is None:
                try:
                    text = path.read_text(encoding="utf-8")
                except (UnicodeDecodeError, OSError):
                    continue
                text_cache[path] = text
            rel_path = path.relative_to(root).as_posix()
            findings.extend(scan_text(text, rel_path, scope, rules))

    findings.sort(key=lambda f: (f.path, f.line, f.rule_id))
    return len(text_cache), findings


def format_finding(finding: Finding) -> str:
    level = "error" if finding.severity == "error" else "warning"
    return f"::{level} file={finding.path},line={finding.line}::[{finding.rule_id}] {finding.message}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository root to scan",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="fail on warnings in addition to errors",
    )
    args = parser.parse_args(argv)

    scanned, findings = check(args.root.resolve())
    for finding in findings:
        print(format_finding(finding))

    errors = sum(1 for f in findings if f.severity == "error")
    warnings = sum(1 for f in findings if f.severity == "warn")
    print(f"check_anti_slop: {scanned} files scanned, {errors} error(s), {warnings} warning(s)")

    if errors > 0 or (args.strict and warnings > 0):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
