"""Rust source and import paths used by the core domain boundary check."""

from __future__ import annotations

import re
from collections.abc import Iterator
from pathlib import Path
from typing import NamedTuple

CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
CFG_TEST = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0"}


def lex(src: str) -> tuple[str, list[tuple[int, str]]]:
    """Rust source with comments and string literals blanked (line breaks kept), and the string literals by offset."""
    code, literals, i, n = list(src), [], 0, len(src)

    def blank(start: int, end: int) -> None:
        for k in range(start, end):
            if code[k] != "\n":
                code[k] = " "

    while i < n:
        c = src[i]
        if src.startswith("//", i):
            end = src.find("\n", i)
            end = n if end == -1 else end
            blank(i, end)
            i = end
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
        elif (m := re.compile(r'b?r(#*)"').match(src, i)) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            close = '"' + m[1]
            end = src.find(close, m.end())
            end = n if end == -1 else end
            literals.append((i, src[m.end():end]))
            blank(i, end + len(close))
            i = end + len(close)
        elif c == '"' or (c == "b" and src.startswith('b"', i) and (i == 0 or not src[i - 1].isalnum())):
            j, buf = i + (2 if c == "b" else 1), []
            while j < n and src[j] != '"':
                if src[j] == "\\" and j + 1 < n:
                    if src[j + 1] == "\n":  # a line continuation drops the break and the next line's indent
                        j += 2
                        while j < n and src[j] in " \t\n\r":
                            j += 1
                        continue
                    buf.append(ESCAPES.get(src[j + 1], src[j + 1]))
                    j += 2
                    continue
                buf.append(src[j])
                j += 1
            literals.append((i, "".join(buf)))
            blank(i, j + 1)
            i = j + 1
        elif c == "'" and (m := CHAR_LITERAL.match(src, i)):
            blank(i, m.end())
            i = m.end()
        else:
            i += 1
    return "".join(code), literals


def test_items(code: str) -> list[tuple[int, int]]:
    """Offsets of each `#[cfg(test)]` item: test code may reach across domains to set rows up."""
    spans = []
    for m in CFG_TEST.finditer(code):
        j = m.end()
        while True:
            while j < len(code) and code[j].isspace():
                j += 1
            if not code.startswith("#[", j):
                break
            j = code.index("]", j) + 1
        depth = 0
        while j < len(code):
            if code[j] == ";" and depth == 0:
                break
            if code[j] == "{":
                depth += 1
            elif code[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        spans.append((m.start(), j + 1))
    return spans


Parts = tuple[str, ...]
IDENT = r"(?:r#)?[A-Za-z_]\w*"
ITEM = re.compile(
    rf"\b(?:use|extern\s+crate)\b\s*(?P<tree>(?:::|[{{\w])[^;]*);"
    rf"|\bmod\s+(?P<module>{IDENT})\s*{{"
    rf"|(?P<brace>[{{}}])"
    rf"|(?P<path>(?:::\s*)?\b(?!(?:return|impl|dyn|as|for|in|match|if|else|let|mut|unsafe|const|where)\b)"
    rf"{IDENT}(?:\s*::\s*{IDENT})+)"
)


def imports(tree: str, prefix: Parts = ()) -> Iterator[tuple[Parts, str]]:
    """Expand a use tree to (path, local name), preserving aliases on self and grouped leaves."""
    brace = tree.find("{")
    if brace < 0:
        path, _, alias = tree.partition(" as ")
        parts = prefix + tuple(path.split("::"))
        if parts[-1:] == ("self",) and len(parts) > 1:
            parts = parts[:-1]
        if parts:
            yield parts, alias or parts[-1]
        return
    if brace:
        prefix += tuple(tree[:brace].removesuffix("::").split("::"))
    start = brace + 1
    depth = 0
    for i in range(start, len(tree)):
        ch = tree[i]
        if ch in ",}" and depth == 0:
            if i > start:
                yield from imports(tree[start:i], prefix)
            if ch == "}":
                break
            start = i + 1
        depth += ch == "{"
        depth -= ch == "}"


class Reference(NamedTuple):
    file: str
    scope: Parts
    path: Parts


class RustPaths:
    """Collect imports before resolving references. Rust items can precede the use that binds them."""

    def __init__(self) -> None:
        self.aliases: dict[Parts, Reference] = {}
        self.references: list[Reference] = []

    def collect(self, file: str, module: Path, code: str) -> None:
        parts = module.with_suffix("").parts
        scope = ("crate",) + (parts[:-1] if parts[-1] == "mod" or parts in {("main",), ("lib",)} else parts)
        for item in ITEM.finditer(code):
            if item["module"]:
                scope += (item["module"].removeprefix("r#"),)
            elif item["brace"] == "{":
                scope += (f"#{item.start()}",)
            elif item["brace"] == "}":
                scope = scope[:-1]
            elif item["tree"]:
                tree = re.sub(r"\s*(::|[{},])\s*", r"\1", item["tree"].replace("r#", ""))
                tree = re.sub(r"\s+", " ", tree).strip()
                for path, alias in imports(tree):
                    ref = Reference(file, scope, path)
                    self.references.append(ref)
                    if alias not in {"*", "_"} and path != (alias,):
                        self.aliases[scope + (alias,)] = ref
            else:
                path = re.sub(r"\s+", "", item["path"]).replace("r#", "")
                self.references.append(Reference(file, scope, tuple(path.split("::"))))

    def absolute(self, ref: Reference) -> Parts:
        scope, path = ref.scope, ref.path
        if path[0] == "":
            return path[1:]
        if path[0] == "crate":
            return path
        if path[0] in {"self", "super"}:
            module = tuple(p for p in scope if not p.startswith("#"))
            if path[0] == "self":
                return module + path[1:]
            while path[:1] == ("super",):
                module, path = module[:-1], path[1:]
            return module + path
        while scope:
            if scope + path[:1] in self.aliases:
                return scope + path
            if not scope[-1].startswith("#"):
                break
            scope = scope[:-1]
        if path[0] == "lina_core":
            return path
        return scope + path

    def resolve(self, ref: Reference) -> Parts:
        path = self.absolute(ref)
        seen: set[Parts] = set()
        while path[:1] == ("crate",):
            for i in range(2, len(path) + 1):
                key = path[:i]
                if key in self.aliases and key not in seen:
                    seen.add(key)
                    path = self.absolute(self.aliases[key]) + path[i:]
                    break
            else:
                break
        return path

    def targets(self, root: str) -> Iterator[tuple[str, str]]:
        for ref in self.references:
            path = self.resolve(ref)
            if len(path) > 1 and path[0] == root:
                yield ref.file, "::".join(path[1:])
