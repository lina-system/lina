"""SQL object names and references for the core domain check."""

from __future__ import annotations

import re
from collections import Counter
from pathlib import Path

from domain_sql_catalog import Catalog
from domain_sql_relations import Relations

DOMAINS = ("talk", "goals", "memory", "world", "permissions", "channels", "capture")
MIGRATIONS = "storage/postgres/migrations"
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
        before = [w if tag != "quoted" else "" for tag, w in tokens[max(0, k - 3):k]]
        if kind == "name" and word == "truncate":
            truncating = True
        elif truncating and not (kind in {"name", "quoted"} or word in {",", "."}):
            truncating = False
        if (kind not in {"name", "quoted"} or k + 2 >= len(tokens) or tokens[k + 1] != ("other", ".")
                or tokens[k + 2][0] not in {"name", "quoted"}):
            continue
        if k and tokens[k - 1] == ("other", "."):
            continue
        schema, name = word, tokens[k + 2][1]
        if schema == owner or (schema, name) not in objects:
            continue
        lead = [w for w in before if w != "only"][-2:]
        if lead[-1:] == ["copy"]:
            rule = "write" if copies_in(tokens, k + 3) else "read"
        elif truncating or lead[-1:] == ["update"] or lead in (["insert", "into"], ["merge", "into"], ["delete", "from"]):
            rule = "write"
        elif k + 3 < len(tokens) and tokens[k + 3] == ("other", "("):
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


def migration_findings(catalog: Catalog) -> Counter:
    tables = {(owner, name) for kind, owner, name, _ in catalog.definitions if kind in {"view", "table"}}
    found: Counter = Counter()
    for (kind, owner, name, _), definition in catalog.definitions.items():
        if owner not in DOMAINS or kind == "table":
            continue
        for rule, schema, table in Relations(tables, definition).found:
            if schema in DOMAINS and schema != owner:
                found[(f"{definition.path}:{owner}.{name}", rule, f"{schema}.{table}")] += 1
    return found
