"""SQL object names and references for the core domain check."""

from __future__ import annotations

import re
from collections import Counter
from collections.abc import Iterator
from pathlib import Path

DOMAINS = ("talk", "goals", "memory", "world", "permissions", "channels")
MIGRATIONS = "services/store/migrations"
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
SQL_TOKEN = re.compile(r"""
    (?P<space>\s+|--[^\n]*)                 # blanks and line comments
  | (?P<value>[Ee]'(?:''|\\.|[^'\\])*'|'(?:''|[^'])*'|(?P<tag>\$(?:[A-Za-z_][A-Za-z0-9_]*)?\$).*?(?P=tag))  # a value
  | (?P<quoted>"(?:""|[^"])*")                 # a quoted identifier
  | (?P<word>[A-Za-z_][A-Za-z0-9_$]*)
  | (?P<other>.)
""", re.S | re.X)
SQL_WORDS = {"select", "insert", "update", "delete", "merge", "truncate", "copy", "from", "join", "into", "returning", "with",
             "values", "where", "exists"}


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


def copies_in(tokens: list[tuple[str, str]], k: int) -> bool:
    """Whether `COPY <table> [(columns)]` from token `k` on is `FROM`, which writes the table, or `TO`, which reads it."""
    if k < len(tokens) and tokens[k][1] == "(":
        while k < len(tokens) and tokens[k][1] != ")":
            k += 1
        k += 1
    return k < len(tokens) and tokens[k][1] == "from"


def sql_references(tokens: list[tuple[str, str]], owner: str, objects: set[tuple[str, str]]) -> set[tuple[str, str]]:
    """(rule, schema.object) of each object of another domain the SQL names: written, called or read."""
    if not any(kind == "name" and word in SQL_WORDS for kind, word in tokens):
        return set()
    found, truncating = set(), False
    for k, (kind, word) in enumerate(tokens):
        before = [w for _, w in tokens[max(0, k - 3):k]]
        if kind == "name" and word == "truncate":
            truncating = True
        elif truncating and not (kind == "name" or word in {",", "."}):
            truncating = False
        if kind != "name" or k + 2 >= len(tokens) or tokens[k + 1][1] != "." or tokens[k + 2][0] != "name":
            continue
        if k and tokens[k - 1][1] == ".":
            continue
        schema, name = word, tokens[k + 2][1]
        if schema == owner or (schema, name) not in objects:
            continue
        lead = [w for w in before if w != "only"][-2:]
        if lead[-1:] == ["copy"]:
            rule = "write" if copies_in(tokens, k + 3) else "read"
        elif truncating or lead[-1:] == ["update"] or lead in (["insert", "into"], ["merge", "into"], ["delete", "from"]):
            rule = "write"
        elif k + 3 < len(tokens) and tokens[k + 3][1] == "(":
            rule = "call"
        else:
            rule = "read"
        found.add((rule, f"{schema}.{name}"))
    return found


NAME = rf"(?:\"?{IDENT}\"?\s*\.\s*)?\"?{IDENT}\"?"
# Every way a migration gives a domain schema an object name. Function bodies, strings and conditional blocks are read
# too: a name that never existed only widens the inventory, and the inventory only tells SQL from prose.
NAMING = re.compile(
    rf"\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:UNLOGGED\s+)?(?:TABLE|VIEW|MATERIALIZED\s+VIEW|FUNCTION|PROCEDURE|SEQUENCE|"
    rf"TYPE|DOMAIN)\s+(?:IF\s+NOT\s+EXISTS\s+)?(?P<created>{NAME})"
    rf"|\bALTER\s+(?:TABLE|VIEW|MATERIALIZED\s+VIEW|FUNCTION|PROCEDURE|SEQUENCE|TYPE|DOMAIN)\s+(?:IF\s+EXISTS\s+)?"
    rf"(?:ONLY\s+)?(?P<altered>{NAME})\s*(?:\([^)]*\))?\s+"
    rf"(?:SET\s+SCHEMA\s+\"?(?P<schema>{IDENT})\"?|RENAME\s+TO\s+\"?(?P<renamed>{IDENT})\"?)"
    rf"|\bSET\s+(?:(?:SESSION|LOCAL)\s+)?search_path\s*(?:TO|=)\s*(?P<path>[^;$]+)",
    re.I,
)


def split_name(name: str) -> list[str]:
    return [part.strip().strip('"').lower() for part in name.split(".")]


def inventory(repo: Path) -> set[tuple[str, str]]:
    """Every (schema, name) a domain schema may have held after any migration: what tells an SQL reference such as
    `talk.messages` from prose such as `talk.md`. An unqualified name counts in every schema of the file's search
    paths, since the file may have set one before it."""
    objects: set[tuple[str, str]] = set()
    for path in sorted((repo / MIGRATIONS).glob("*.sql")):
        sql = path.read_text(encoding="utf-8")
        schemas = {"public"} | {part.strip(" '\"").lower() for m in NAMING.finditer(sql) if m["path"]
                                 for part in m["path"].split(",")}
        for m in NAMING.finditer(sql):
            if m["path"]:
                continue
            parts = split_name(m["created"] or m["altered"])
            homes = [parts[0]] if len(parts) == 2 else sorted(schemas)
            name = parts[-1]
            if m["schema"]:
                homes = [m["schema"].lower()]
            elif m["renamed"]:
                name = m["renamed"].lower()
            objects.update((home, name) for home in homes)
    return {o for o in objects if o[0] in DOMAINS}


def input_type(argument: list[str]) -> str:
    """Keep the full type whether the declaration includes a parameter name or just a type."""
    if argument[0] in {"in", "inout", "variadic"}:
        argument = argument[1:]
    compound = {("double", "precision"), ("character", "varying"), ("char", "varying"), ("bit", "varying"),
                ("national", "char"), ("national", "character"), ("timestamp", "with"), ("timestamp", "without"),
                ("time", "with"), ("time", "without")}
    if len(argument) > 1 and argument[1] not in {".", "[", "(", "%", "array"} and tuple(argument[:2]) not in compound:
        argument = argument[1:]
    name = " ".join(argument).removesuffix(" array").replace(" [ ]", "")
    normalized = {
        "timestamptz": "timestamp with time zone",
        "timestamp": "timestamp without time zone",
        "timetz": "time with time zone",
        "time": "time without time zone",
    }.get(name, name)
    return normalized + ("[]" if argument[-1] in {"]", "array"} else "")


def signature(words: list[str], start: int) -> tuple[tuple[str, ...], int]:
    """Return the input types and the position after the closing parenthesis."""
    types = []
    argument: list[str] = []
    depth = 0
    for i in range(start + 1, len(words)):
        word = words[i]
        if not depth and word in {",", ")"}:
            if argument and argument[0] != "out":
                for marker in ("default", "="):
                    if marker in argument:
                        argument = argument[:argument.index(marker)]
                types.append(input_type(argument))
            if word == ")":
                return tuple(types), i + 1
            argument = []
        else:
            depth += word in {"(", "["}
            depth -= word in {")", "]"}
            argument.append(word)
    return tuple(types), len(words)


def function_body(value: str) -> list[tuple[str, str]]:
    if value.startswith("$"):
        width = value.index("$", 1) + 1
        return sql_tokens(value[width:-width])
    return sql_tokens(value[value.index("'") + 1:-1].replace("''", "'"))


def statements(path: Path) -> Iterator[list[tuple[str, str]]]:
    """Split only at top-level semicolons. Quoted function bodies are single tokens."""
    tokens = sql_tokens(path.read_text(encoding="utf-8"))
    tokens.append(("other", ";"))
    start = 0
    for end, token in enumerate(tokens):
        if token == ("other", ";"):
            if start < end:
                yield tokens[start:end]
            start = end + 1


def migration_findings(repo: Path, objects: set[tuple[str, str]]) -> Counter:
    """Replay domain function and view definitions in migration order."""
    latest = {}
    for path in sorted((repo / MIGRATIONS).glob("*.sql")):
        for statement in statements(path):
            words = [word for _, word in statement]
            if words[0] not in {"create", "alter", "drop"}:
                continue
            i = 3 if words[1:3] == ["or", "replace"] else 1
            if words[i:i + 1] == ["materialized"]:
                i += 1
            if words[i:i + 1] not in (["function"], ["view"]):
                continue
            kind = words[i]
            i += 3 if words[i + 1:i + 3] == ["if", "exists"] else 1
            while i + 2 < len(words) and words[i + 1] == ".":
                owner, name = words[i], words[i + 2]
                i += 3
                args = ()
                if kind == "function" and words[i:i + 1] == ["("]:
                    args, i = signature(words, i)
                elif kind == "function":
                    # Without a parameter list PostgreSQL requires an unambiguous function name.
                    matches = [k[3] for k in latest if k[:3] == (kind, owner, name)]
                    if len(matches) != 1:
                        break
                    args = matches[0]
                key = kind, owner, name, args
                if words[0] == "alter":
                    if key in latest and words[i:i + 2] == ["set", "schema"]:
                        latest[kind, words[i + 2], name, args] = latest.pop(key)
                    elif key in latest and words[i:i + 2] == ["rename", "to"]:
                        latest[kind, owner, words[i + 2], args] = latest.pop(key)
                    break
                if words[0] == "drop":
                    latest.pop(key, None)
                    if words[i:i + 1] != [","]:
                        break
                    i += 1
                    continue
                if "as" in words[i:]:
                    body = statement[words.index("as", i) + 1:]
                    if kind == "function" and body and body[0][0] == "value":
                        body = function_body(body[0][1])
                    latest[key] = path.relative_to(repo).as_posix(), body
                break

    found: Counter = Counter()
    for (_, owner, name, _), (path, body) in latest.items():
        if owner not in DOMAINS:
            continue
        for rule, target in sql_references(body, owner, objects):
            if rule != "call":
                found[(f"{path}:{owner}.{name}", rule, target)] += 1
    return found
