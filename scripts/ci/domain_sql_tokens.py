"""Lex SQL literals and migration statements for the domain boundary check."""

from __future__ import annotations

import re
from collections.abc import Iterator

SQL_TOKEN = re.compile(r"""
    (?P<space>\s+|--[^\n]*)                 # blanks and line comments
  | (?P<value>[Ee]'(?:''|\\.|[^'\\])*'|'(?:''|[^'])*'|(?P<tag>\$(?:[A-Za-z_][A-Za-z0-9_]*)?\$).*?(?P=tag))  # a value
  | (?P<quoted>"(?:""|[^"])*")                 # a quoted identifier
  | (?P<word>[A-Za-z_][A-Za-z0-9_$]*)
  | (?P<other>.)
""", re.S | re.X)


def block_end(text: str, i: int) -> int:
    """Where the block comment opening at `i` ends: PostgreSQL nests them, so each `/*` needs its own `*/`."""
    depth = 0
    while i < len(text):
        if text.startswith("/*", i):
            depth, i = depth + 1, i + 2
        elif text.startswith("*/", i):
            depth, i = depth - 1, i + 2
            if not depth:
                return i
        else:
            i += 1
    return i


def sql_tokens(text: str) -> list[tuple[str, str]]:
    """(kind, text) of each SQL token, without blanks and comments; a word lower-cased, a quoted name unquoted."""
    out, i = [], 0
    while i < len(text):
        if text.startswith("/*", i):
            i = block_end(text, i)
            continue
        m = SQL_TOKEN.match(text, i)
        i, kind = m.end(), m.lastgroup
        if kind == "space":
            continue
        if kind == "word":
            out.append(("name", m[0].lower()))
        elif kind == "quoted":
            out.append(("name", m[0][1:-1].replace('""', '"')))
        else:
            out.append((kind, m[0]))
    return out


def unquote(value: str) -> str:
    if value.startswith("$"):
        width = value.index("$", 1) + 1
        return value[width:-width]
    return value[value.index("'") + 1:-1].replace("''", "'")


def statements(tokens: list[tuple[str, str]]) -> Iterator[list[tuple[str, str]]]:
    """A SQL-standard body closes with `; END`, unlike an expression's `CASE ... END`."""
    start = depth = 0
    for i, token in enumerate(tokens):
        if token == ("name", "atomic") and i and tokens[i - 1] == ("name", "begin"):
            depth += 1
        elif depth and token == ("name", "end") and tokens[i - 1] == ("other", ";"):
            depth -= 1
        elif not depth and token == ("other", ";"):
            if start < i:
                yield tokens[start:i]
            start = i + 1
    if start < len(tokens):
        yield tokens[start:]


def do_commands(command: list[tuple[str, str]]) -> Iterator[list[tuple[str, str]]]:
    """Skip a PL/pgSQL prefix such as BEGIN or IF ... THEN before a definition."""
    for i, token in enumerate(command):
        if token[0] == "name" and token[1] in {"create", "alter", "drop", "set", "reset", "perform"}:
            yield command[i:]
            return
        if token == ("name", "execute"):
            i += 1
            if command[i:i + 2] == [("name", "format"), ("other", "(")]:
                i += 2
            # Migration 0007 splits a format template across adjacent SQL literals.
            start = i
            while i < len(command) and command[i][0] == "value":
                i += 1
            sql = "".join(unquote(value) for _, value in command[start:i])
            yield from migration_statements(sql_tokens(sql))
            return


def migration_statements(tokens: list[tuple[str, str]]) -> Iterator[list[tuple[str, str]]]:
    """Unwrap DO blocks and literal EXECUTE commands. Leave unrelated strings as values."""
    for statement in statements(tokens):
        if statement[0] != ("name", "do"):
            yield statement
            continue
        for kind, value in statement:
            if kind != "value":
                continue
            for command in statements(sql_tokens(unquote(value))):
                yield from do_commands(command)
