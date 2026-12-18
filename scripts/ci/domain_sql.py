"""SQL object names and references for the core domain check."""

from __future__ import annotations

import re
from collections import Counter
from pathlib import Path

from domain_sql_catalog import Catalog, SearchPath, Tokens

DOMAINS = ("talk", "goals", "memory", "world", "permissions", "channels")
MIGRATIONS = "services/store/migrations"
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
SQL_WORDS = {"select", "insert", "update", "delete", "merge", "truncate", "copy", "from", "join", "into", "returning", "with",
             "values", "where", "exists", "table"}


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
    rf"(?:SET\s+SCHEMA\s+\"?(?P<schema>{IDENT})\"?|RENAME\s+TO\s+\"?(?P<renamed>{IDENT})\"?)",
    re.I,
)


def split_name(name: str) -> list[str]:
    return [part.strip().strip('"').lower() for part in name.split(".")]


def inventory(repo: Path) -> Catalog:
    """Replay unqualified names in order. Also collect explicit names inside conditional or quoted SQL."""
    catalog = Catalog()
    for path in sorted((repo / MIGRATIONS).glob("*.sql")):
        sql = path.read_text(encoding="utf-8")
        catalog.replay(path.relative_to(repo).as_posix(), sql)
        for m in NAMING.finditer(sql):
            parts = split_name(m["created"] or m["altered"])
            if len(parts) == 2:
                catalog.names.add(((m["schema"] or parts[0]).lower(), (m["renamed"] or parts[1]).lower()))
    catalog.names = {o for o in catalog.names if o[0] in DOMAINS}
    return catalog


def qualify_relations(body: Tokens, search: SearchPath, relations: set[tuple[str, str]]) -> Tokens:
    """Qualify table positions only. A column, alias or set-returning function isn't a table."""
    words = [word for _, word in body]
    qualified: Tokens = []
    ctes: set[str] = set()
    from_depths: set[int] = set()
    depth = 0
    for i, (kind, word) in enumerate(body):
        if word == ";":
            ctes.clear()
            from_depths.clear()
        elif word == "(":
            depth += 1
        elif word == ")":
            from_depths.discard(depth)
            depth -= 1
        if kind == "name" and i:
            prev = words[i - 1]
            if prev in {"with", "recursive", ","}:
                j = i + 1
                if words[j:j + 1] == ["("] and ")" in words[j:]:
                    j = words.index(")", j) + 1
                if words[j:j + 1] == ["as"]:
                    ctes.add(word)
            if word == "from":
                from_depths.add(depth)
            elif word in {"where", "group", "order", "limit", "returning", "union", "on", "having"}:
                from_depths.discard(depth)
            if i > 1 and (prev in {"only", "lateral"} or words[i - 2:i] == ["truncate", "table"]):
                prev = words[i - 2]
            source = prev in {"from", "join", "using", "table"} or (prev == "," and depth in from_depths)
            target = prev in {"update", "truncate", "copy"} or (prev == "into" and words[i - 2] in {"insert", "merge"})
            if (target or (source and word not in ctes and words[i + 1:i + 2] != ["("])) and words[i + 1:i + 2] != ["."]:
                schema = next((s for s in search if (s, word) in relations), None)
                if schema:
                    qualified.extend([("name", schema), ("other", ".")])
        qualified.append((kind, word))
    return qualified


def migration_findings(catalog: Catalog) -> Counter:
    relations = {(owner, name) for kind, owner, name, _ in catalog.definitions if kind in {"view", "table"}}
    found: Counter = Counter()
    for (_, owner, name, _), definition in catalog.definitions.items():
        if owner not in DOMAINS or not definition.body:
            continue
        body = qualify_relations(definition.body, definition.search, relations)
        for rule, target in sql_references(body, owner, catalog.names):
            if rule != "call":
                found[(f"{definition.path}:{owner}.{name}", rule, target)] += 1
    return found
