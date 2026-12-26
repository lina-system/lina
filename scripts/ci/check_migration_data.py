#!/usr/bin/env python3
"""Fail when a change adds a store migration that removes stored data.

    python scripts/ci/check_migration_data.py --base HEAD^1
    python scripts/ci/check_migration_data.py --base A --head B
"""

from __future__ import annotations

import argparse
import re
import sys
from collections import namedtuple
from pathlib import Path

from check_migration_numbers import GitError, _commit, _git, migrations_at

# Context-sensitive DROP targets that do not remove stored rows.
DROPPED_ALONE = {
    "INDEX", "POLICY", "FUNCTION", "PROCEDURE", "ROUTINE", "AGGREGATE",
    "TRIGGER", "EVENT TRIGGER", "VIEW", "MATERIALIZED VIEW", "RULE", "OPERATOR",
}
DROPPED_FROM_A_COLUMN = {"DEFAULT", "NOT NULL", "EXPRESSION", "IDENTITY"}
DROPPED_FROM_A_DOMAIN = {"CONSTRAINT", "DEFAULT", "NOT NULL"}

# Migrations whose pull request reviewed, object by object, what their DROP statements remove. The mark covers the
# named file's DROPs only: CASCADE, DELETE and TRUNCATE are refused there as anywhere.
REVIEWED_DROPS = frozenset({
    "storage/postgres/migrations/0204_unread_tables.sql",
    "storage/postgres/migrations/0205_test_only_tables.sql",
    "storage/postgres/migrations/0206_domain_schemas.sql",
    "storage/postgres/migrations/0419_world_unanswered_first_message.sql",  # a constant of the kind table nobody read
    "storage/postgres/migrations/0461_cognition_owns_affection.sql",  # three tables, after both copies equal them
})

_DOLLAR = re.compile(r"\$(?:[A-Za-z_][A-Za-z0-9_]*)?\$")
_DO_HEAD = re.compile(r"\s*DO(?:\s+LANGUAGE\s+\w+)?\s*", re.IGNORECASE)
_DROP = re.compile(r"\bDROP\s+(\w+)(?:\s+(\w+))?", re.IGNORECASE)
_ALTER_TABLE = re.compile(r"\bALTER\s+(?:FOREIGN\s+)?TABLE\b", re.IGNORECASE)
_ALTER_DOMAIN = re.compile(r"\bALTER\s+DOMAIN\b", re.IGNORECASE)
_ALTER_COLUMN = re.compile(r"\bALTER\s+(?:COLUMN\s+)?\w+\s+$", re.IGNORECASE)
_DROP_BEHAVIOUR = re.compile(r"\b(?:(DELETE|UPDATE)\s+)?CASCADE\b", re.IGNORECASE)
_DELETE = re.compile(r"\b(?:DELETE\s+FROM|THEN\s+DELETE)\b", re.IGNORECASE)
_TRUNCATE = re.compile(r"\bTRUNCATE\b", re.IGNORECASE)
_PRIVILEGES = re.compile(r"\b(?:GRANT|REVOKE)\b", re.IGNORECASE)
# The events a trigger fires on, which name TRUNCATE and run none: `CREATE TRIGGER t BEFORE TRUNCATE ON ...`.
_EVENT = r"(?:INSERT|DELETE|TRUNCATE|UPDATE(?:\s+OF\s+\w+(?:\s*,\s*\w+)*)?)"
_TRIGGER_EVENTS = re.compile(
    rf"\bCREATE\s+(?:OR\s+REPLACE\s+)?TRIGGER\s+\w+\s+(?:BEFORE|AFTER|INSTEAD\s+OF)\s+"
    rf"({_EVENT}(?:\s+OR\s+{_EVENT})*)\s+ON\b",
    re.IGNORECASE,
)
_STATEMENT = re.compile(r"[^;]+")

Finding = namedtuple("Finding", "path line what")

def _fill(text: str, char: str) -> str:
    return re.sub(r"[^\n]", char, text)

def _quote_end(sql: str, i: int, backslash: bool) -> int:
    quote, i = sql[i], i + 1
    while i < len(sql):
        if backslash and sql[i] == "\\":
            i += 2
        elif sql.startswith(quote * 2, i):
            i += 2
        elif sql[i] == quote:
            return i + 1
        else:
            i += 1
    return len(sql)

def _block_comment_end(sql: str, i: int) -> int:
    depth = 0
    while i < len(sql):
        if sql.startswith("/*", i):
            depth, i = depth + 1, i + 2
        elif sql.startswith("*/", i):
            depth, i = depth - 1, i + 2
            if depth == 0:
                return i
        else:
            i += 1
    return len(sql)

def mask(sql: str) -> str:
    """Blank comments, strings, and non-DO bodies while preserving line offsets; quoted identifiers become underscores."""
    out: list[str] = []
    statement_start = i = 0
    while i < len(sql):
        char = sql[i]
        if sql.startswith("--", i):
            end = len(sql) if (pos := sql.find("\n", i)) < 0 else pos
            piece = _fill(sql[i:end], " ")
        elif sql.startswith("/*", i):
            end = _block_comment_end(sql, i)
            piece = _fill(sql[i:end], " ")
        elif char == "'":
            escaped = sql[i - 1 : i] in ("e", "E") and not (i > 1 and (sql[i - 2].isalnum() or sql[i - 2] == "_"))
            end = _quote_end(sql, i, escaped)
            head = "".join(out[statement_start:])
            piece = (" " + mask(sql[i + 1 : end - 1]) + " ") if _DO_HEAD.fullmatch(head[:-1] if escaped else head) else _fill(sql[i:end], " ")
        elif char == '"':
            end = _quote_end(sql, i, False)
            piece = _fill(sql[i:end], "_")
        elif char == "$" and not (i > 0 and (sql[i - 1].isalnum() or sql[i - 1] == "_")) and (dollar := _DOLLAR.match(sql, i)):
            tag = dollar.group(0)
            close = sql.find(tag, dollar.end())
            body_end, end = (len(sql), len(sql)) if close < 0 else (close, close + len(tag))
            if _DO_HEAD.fullmatch("".join(out[statement_start:])):
                piece = _fill(tag, " ") + mask(sql[dollar.end() : body_end]) + _fill(sql[body_end:end], " ")
            else:
                piece = _fill(sql[i:end], " ")
        else:
            end, piece = i + 1, char
        out.append(piece)
        if piece == ";":
            statement_start = len(out)
        i = end
    return "".join(out)

def _holds_no_rows(before: str, first: str, second: str) -> bool:
    names = {first.upper(), f"{first} {second}".upper()}
    if _ALTER_TABLE.search(before):
        return bool(_ALTER_COLUMN.search(before) and names & DROPPED_FROM_A_COLUMN) or first.upper() == "CONSTRAINT"
    if _ALTER_DOMAIN.search(before):
        return bool(names & DROPPED_FROM_A_DOMAIN)
    return bool(names & DROPPED_ALONE)

def judge(path: str, sql: str) -> tuple[Finding, ...]:
    masked = mask(sql)
    line = lambda offset: masked.count("\n", 0, offset) + 1
    found: list[Finding] = []
    for statement in _STATEMENT.finditer(masked):
        text, start = statement.group(0), statement.start()
        cascade = any(not b.group(1) for b in _DROP_BEHAVIOUR.finditer(text))
        for drop in _DROP.finditer(text):
            first = drop.group(1)
            removes_rows = not _holds_no_rows(text[: drop.start()], first, drop.group(2) or "")
            if cascade:
                found.append(Finding(path, line(start + drop.start()), f"DROP {first} ... CASCADE"))
            elif removes_rows:
                found.append(Finding(path, line(start + drop.start()), f"DROP {first}"))
        found.extend(Finding(path, line(start + d.start()), "DELETE") for d in _DELETE.finditer(text))
        events = [trigger.span(1) for trigger in _TRIGGER_EVENTS.finditer(text)]
        found.extend(
            Finding(path, line(start + t.start()), "TRUNCATE")
            for t in _TRUNCATE.finditer(text)
            if not _PRIVILEGES.search(text, 0, t.start()) and not any(a <= t.start() < b for a, b in events)
        )
    return tuple(sorted(found, key=lambda item: item.line))

def reviewed(finding: Finding) -> bool:
    return finding.path in REVIEWED_DROPS and finding.what.startswith("DROP ") and not finding.what.endswith("CASCADE")

def render(finding: Finding) -> str:
    return (
        f"::error file={finding.path},line={finding.line}::{finding.path}:{finding.line} "
        f"runs {finding.what}, which removes stored data; a migration that must do this "
        "changes scripts/ci/check_migration_data.py in the same pull request"
    )

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="base commit (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base_names = {item.path.rsplit("/", 1)[-1] for item in migrations_at(repo, args.base)}
        head = _commit(repo, args.head)
        added = [item.path for item in migrations_at(repo, head) if item.path.rsplit("/", 1)[-1] not in base_names]
        found = [f for path in added for f in judge(path, _git(repo, "show", f"{head}:{path}"))]
    except GitError as exc:
        print(f"check_migration_data: {exc}", file=sys.stderr)
        return 2
    findings = [item for item in found if not reviewed(item)]
    if findings:
        print("\n".join(render(item) for item in findings))
        return 1
    marked = sorted({item.path for item in found})
    for path in marked:
        print(f"check_migration_data: {path} drops stored data, as its reviewed mark allows")
    print(f"check_migration_data: {len(added) - len(marked)} added migration(s) remove no data")
    return 0

if __name__ == "__main__":
    sys.exit(main())
