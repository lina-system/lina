"""SQL object names and references for the core domain check."""

from __future__ import annotations

import re
from collections import Counter
from pathlib import Path

from domain_sql_tokens import migration_statements, sql_tokens, unquote

DOMAINS = ("talk", "goals", "memory", "world", "permissions", "channels")
MIGRATIONS = "services/store/migrations"
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
SQL_WORDS = {"select", "insert", "update", "delete", "merge", "truncate", "copy", "from", "join", "into", "returning", "with",
             "values", "where", "exists"}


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


def definition_body(tokens: list[tuple[str, str]]) -> list[tuple[str, str]]:
    """Find the body before any AS aliases inside a query."""
    for i, token in enumerate(tokens):
        if token == ("name", "as"):
            if i + 1 < len(tokens) and tokens[i + 1][0] == "value":
                return sql_tokens(unquote(tokens[i + 1][1]))
            return tokens[i + 1:]
        if token == ("name", "return") or tokens[i:i + 2] == [("name", "begin"), ("name", "atomic")]:
            return tokens[i:]
    return []


def migration_findings(repo: Path, objects: set[tuple[str, str]]) -> Counter:
    """Replay functions, procedures and views in migration order."""
    latest = {}
    for path in sorted((repo / MIGRATIONS).glob("*.sql")):
        for statement in migration_statements(sql_tokens(path.read_text(encoding="utf-8"))):
            words = [word for _, word in statement]
            if words[0] not in {"create", "alter", "drop"}:
                continue
            i = 3 if words[1:3] == ["or", "replace"] else 1
            if words[i:i + 1] == ["materialized"]:
                i += 1
            if words[i:i + 1] not in (["function"], ["procedure"], ["view"]):
                continue
            kind = words[i]
            i += 3 if words[i + 1:i + 3] == ["if", "exists"] else 1
            while i + 2 < len(words) and words[i + 1] == ".":
                owner, name = words[i], words[i + 2]
                i += 3
                args = ()
                if kind != "view" and words[i:i + 1] == ["("]:
                    args, i = signature(words, i)
                elif kind != "view":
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
                latest[key] = path.relative_to(repo).as_posix(), definition_body(statement[i:])
                break

    found: Counter = Counter()
    for (_, owner, name, _), (path, body) in latest.items():
        if owner not in DOMAINS:
            continue
        for rule, target in sql_references(body, owner, objects):
            if rule != "call":
                found[(f"{path}:{owner}.{name}", rule, target)] += 1
    return found
