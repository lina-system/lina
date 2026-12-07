#!/usr/bin/env python3
"""Fail when a change adds a store migration that removes stored data.

Judged on the trees of two commits, like ``check_migration_numbers.py``: only the files under
``services/store/migrations`` that the head adds. A finding is, outside comments, string
literals, quoted identifiers and function bodies:

* ``DROP`` of anything that holds rows (the tables below name what does not), or any ``DROP``
  statement with ``CASCADE``;
* ``DELETE FROM``, or the ``DELETE`` action of a ``MERGE``;
* ``TRUNCATE``, except as a privilege in a ``GRANT`` or ``REVOKE``.

The body of a ``DO`` statement runs during the migration, so it is judged as SQL. Not judged:
SQL a migration builds as a string (``EXECUTE``), and a function it creates and then calls.

There is no override: a migration that must remove data changes this check in the same pull
request, where the review sees it.

    python scripts/ci/check_migration_data.py --base HEAD^1
    python scripts/ci/check_migration_data.py --base A --head B

Exit codes: 0 = ok, 1 = an added migration removes data, 2 = git or usage error.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

from check_migration_numbers import GitError, _commit, _git, migrations_at

# What a DROP may name without removing rows, by where it stands. A word after DROP is not enough:
# ``ALTER TABLE t DROP policy`` drops a column named policy.
DROPPED_ALONE = {
    "INDEX": "rebuilt from the table",
    "POLICY": "a rule over rows",
    "FUNCTION": "code",
    "PROCEDURE": "code",
    "ROUTINE": "code",
    "AGGREGATE": "code",
    "TRIGGER": "code",
    "EVENT TRIGGER": "code",
    "VIEW": "a query over tables",
    "MATERIALIZED VIEW": "a cache of a query over tables",
    "RULE": "a query rewrite",
    "OPERATOR": "code",
}
DROPPED_FROM_A_COLUMN = {
    "DEFAULT": "a column default, the column stays",
    "NOT NULL": "a rule over rows",
    "EXPRESSION": "a generated column becomes a plain one, its values stay",
    "IDENTITY": "a column default, the column stays",
}
DROPPED_FROM_A_DOMAIN = {
    "CONSTRAINT": "a rule over values",
    "DEFAULT": "a default, the values stay",
    "NOT NULL": "a rule over values",
}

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
_STATEMENT = re.compile(r"[^;]+")


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    what: str


def _fill(text: str, char: str) -> str:
    """Keeps newlines, so offsets and line numbers in the masked text match the file."""
    return re.sub(r"[^\n]", char, text)


def _in_word(sql: str, i: int) -> bool:
    """Whether sql[i] continues a word, as the ``$`` of ``a$b`` or the ``E`` of ``ELSE'x'``."""
    return i > 0 and (sql[i - 1].isalnum() or sql[i - 1] == "_")


def _quote_end(sql: str, i: int, backslash: bool) -> int:
    quote = sql[i]
    i += 1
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
            depth += 1
            i += 2
        elif sql.startswith("*/", i):
            depth -= 1
            i += 2
            if depth == 0:
                return i
        else:
            i += 1
    return len(sql)


def mask(sql: str) -> str:
    """The SQL with everything that does not run at migration time blanked, same length.

    Quoted identifiers become underscores, not spaces, so ``DROP "name"`` still has a target.
    """
    out: list[str] = []
    statement_start = 0
    i = 0
    while i < len(sql):
        char = sql[i]
        if sql.startswith("--", i):
            end = sql.find("\n", i)
            end = len(sql) if end < 0 else end
            piece = _fill(sql[i:end], " ")
        elif sql.startswith("/*", i):
            end = _block_comment_end(sql, i)
            piece = _fill(sql[i:end], " ")
        elif char == "'":
            escaped = sql[i - 1 : i] in ("e", "E") and not _in_word(sql, i - 1)
            end = _quote_end(sql, i, escaped)
            head = "".join(out[statement_start:])
            if _DO_HEAD.fullmatch(head[:-1] if escaped else head):
                piece = " " + mask(sql[i + 1 : end - 1]) + " "
            else:
                piece = _fill(sql[i:end], " ")
        elif char == '"':
            end = _quote_end(sql, i, False)
            piece = _fill(sql[i:end], "_")
        elif char == "$" and not _in_word(sql, i) and (dollar := _DOLLAR.match(sql, i)):
            tag = dollar.group(0)
            close = sql.find(tag, dollar.end())
            body_end = len(sql) if close < 0 else close
            end = len(sql) if close < 0 else close + len(tag)
            if _DO_HEAD.fullmatch("".join(out[statement_start:])):
                piece = (
                    _fill(tag, " ")
                    + mask(sql[dollar.end() : body_end])
                    + _fill(sql[body_end:end], " ")
                )
            else:
                piece = _fill(sql[i:end], " ")
        else:
            end = i + 1
            piece = char
        out.append(piece)
        if piece == ";":
            statement_start = len(out)
        i = end
    return "".join(out)


def _holds_no_rows(before: str, first: str, second: str) -> bool:
    """Whether ``DROP first second``, standing after ``before`` in its statement, removes no row."""
    names = {first.upper(), f"{first} {second}".upper()}
    if _ALTER_TABLE.search(before):
        on_a_column = (
            _ALTER_COLUMN.search(before) and names & DROPPED_FROM_A_COLUMN.keys()
        )
        return bool(on_a_column) or first.upper() == "CONSTRAINT"
    if _ALTER_DOMAIN.search(before):
        return bool(names & DROPPED_FROM_A_DOMAIN.keys())
    return bool(names & DROPPED_ALONE.keys())


def judge(path: str, sql: str) -> tuple[Finding, ...]:
    masked = mask(sql)

    def line(offset: int) -> int:
        return masked.count("\n", 0, offset) + 1

    found = []
    for statement in _STATEMENT.finditer(masked):
        text, start = statement.group(0), statement.start()
        cascade = any(
            not behaviour.group(1) for behaviour in _DROP_BEHAVIOUR.finditer(text)
        )
        for drop in _DROP.finditer(text):
            first = drop.group(1)
            if not _holds_no_rows(text[: drop.start()], first, drop.group(2) or ""):
                found.append(Finding(path, line(start + drop.start()), f"DROP {first}"))
            elif cascade:
                found.append(
                    Finding(
                        path, line(start + drop.start()), f"DROP {first} ... CASCADE"
                    )
                )
        for delete in _DELETE.finditer(text):
            found.append(Finding(path, line(start + delete.start()), "DELETE"))
        for truncate in _TRUNCATE.finditer(text):
            if not _PRIVILEGES.search(text, 0, truncate.start()):
                found.append(Finding(path, line(start + truncate.start()), "TRUNCATE"))
    return tuple(sorted(found, key=lambda item: item.line))


def render(finding: Finding) -> str:
    return (
        f"::error file={finding.path},line={finding.line}::{finding.path}:{finding.line} "
        f"runs {finding.what}, which removes stored data; a migration that must do this "
        "changes scripts/ci/check_migration_data.py in the same pull request"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--base", default="HEAD^1", help="base commit (default: HEAD^1)"
    )
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base_paths = {item.path for item in migrations_at(repo, args.base)}
        head = _commit(repo, args.head)
        added = [
            item.path
            for item in migrations_at(repo, head)
            if item.path not in base_paths
        ]
        findings = [
            finding
            for path in added
            for finding in judge(path, _git(repo, "show", f"{head}:{path}"))
        ]
    except GitError as exc:
        print(f"check_migration_data: {exc}", file=sys.stderr)
        return 2
    if findings:
        print("\n".join(render(item) for item in findings))
        return 1
    print(f"check_migration_data: {len(added)} added migration(s) remove no data")
    return 0


if __name__ == "__main__":
    sys.exit(main())
