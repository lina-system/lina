#!/usr/bin/env python3
"""Fail when lina-core code crosses a core domain boundary that is not already listed as known debt.

    python3 scripts/ci/check_domain_boundaries.py            # check the working tree
    python3 scripts/ci/check_domain_boundaries.py --shrink   # drop allowlist entries the code no longer has

ARCHITECTURE.md (Core domains) gives each of talk, goals, memory, world and permissions its own code and schema,
and the arrows of its diagram the only directions one domain may use another. Three rules follow:

- use:   production code under crates/lina-core/src/<domain> names `crate::<other domain>` only along an arrow
         (talk -> goals, memory, world, permissions; goals -> memory, world, permissions; memory -> permissions;
         world -> permissions, since every risky call passes permissions first).
- read / write / call: an SQL string in a domain's production code names only its own schema's tables, views and
         functions, and `public`. Even along an arrow it goes through the owning domain's code.
- table: a shared-platform table (PLATFORM_TABLES) ends up in `public` once every migration has run, not in a domain.

Each finding has an identity that survives line moves: the file, the rule and the target (a `crate::` path, a
schema-qualified object, or a table), and for SQL the number of string literals that name it. The allowlist holds
the debt that existed when the check began. The check fails on a finding the allowlist lacks or exceeds, so a new
crossing is caught even when an old one is removed in the same change, and on an allowlist entry the code no longer
has, so a crossing once removed cannot come back unnoticed.
"""

from __future__ import annotations

import argparse
import re
import sys
from collections import Counter
from pathlib import Path

DOMAINS = ("talk", "goals", "memory", "world", "permissions")
ARROWS = {
    "talk": {"goals", "memory", "world", "permissions"},
    "goals": {"memory", "world", "permissions"},
    "memory": {"permissions"},
    "world": {"permissions"},
    "permissions": set(),
}
# ARCHITECTURE.md, core domain rules: event streams, the model usage ledger, install settings, push notifications,
# the scheduler and the node registry.
PLATFORM_TABLES = {"events", "model_calls", "settings", "pushes", "push_subscriptions",
                   "routines", "fires", "nodes", "node_asks"}
SRC = "crates/lina-core/src"
MIGRATIONS = "services/store/migrations"
ALLOWLIST = ".github/domain-boundary-allowlist.txt"
RULES = ("use", "read", "write", "call", "table")

IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
CFG_TEST = re.compile(r"#\[cfg\(test\)\]")
USE_CRATE = re.compile(r"\buse\s+crate::")
CRATE_PATH = re.compile(rf"\bcrate::((?:{IDENT}::)*{IDENT})")
SQL_WORD = re.compile(r"\b(SELECT|INSERT|UPDATE|DELETE|MERGE|TRUNCATE|FROM|JOIN|INTO|RETURNING|WITH|VALUES|WHERE|EXISTS)\b",
                      re.I)
QUALIFIED = re.compile(rf"(?<![A-Za-z0-9_.:@\"])\"?({'|'.join(DOMAINS)})\"?\s*\.\s*\"?([a-z_][a-z0-9_]*)\"?(?![A-Za-z0-9_])",
                       re.I)
WRITE_BEFORE = re.compile(r"(?:INSERT\s+INTO|UPDATE|DELETE\s+FROM|MERGE\s+INTO|TRUNCATE(?:\s+TABLE)?)\s+(?:ONLY\s+)?$",
                          re.I)
NAME = rf"(?:\"?{IDENT}\"?\.)?\"?{IDENT}\"?"
DDL = re.compile(
    rf"\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:UNLOGGED\s+)?(?P<ckind>TABLE|VIEW|MATERIALIZED\s+VIEW|FUNCTION|PROCEDURE|"
    rf"SEQUENCE|TYPE|DOMAIN)\s+(?:IF\s+NOT\s+EXISTS\s+)?(?P<cname>{NAME})"
    rf"|\bALTER\s+(?P<akind>TABLE|VIEW|MATERIALIZED\s+VIEW|FUNCTION|PROCEDURE|SEQUENCE|TYPE|DOMAIN)\s+"
    rf"(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?(?P<aname>{NAME})\s*(?:\([^)]*\))?\s+"
    rf"(?:SET\s+SCHEMA\s+(?P<schema>{IDENT})|RENAME\s+TO\s+(?P<rename>{IDENT}))"
    rf"|\bDROP\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?P<dropped>{NAME}(?:\s*,\s*{NAME})*)"
    rf"|\bDROP\s+SCHEMA\s+(?:IF\s+EXISTS\s+)?(?P<dschema>{IDENT})"
    # A statement of its own, not a function's `SET search_path` clause. The runner runs each file in one
    # transaction, so `SET LOCAL` lasts as long as `SET` does.
    r"|(?:\A|;)\s*SET\s+(?:(?:SESSION|LOCAL)\s+)?search_path\s*(?:TO|=)\s*(?P<path>[^;]+)",
    re.I,
)


def qualified(name: str, path: list[str], existing: dict | None = None) -> tuple[str, str]:
    """A schema-qualified name; an unqualified one resolves along the migration's search_path, as Postgres does."""
    parts = name.replace('"', "").lower().split(".")
    if len(parts) == 2:
        return parts[0], parts[1]
    found = [schema for schema in path if existing is not None and (schema, parts[0]) in existing]
    return (found or path)[0], parts[0]


DOLLAR_QUOTED = re.compile(r"(\$[A-Za-z_]*\$).*?\1", re.S)


def executed_sql(sql: str) -> str:
    """A migration without its comments and without the bodies of the functions it defines: only a `DO` block's body
    runs while the migration runs."""
    sql = re.sub(r"/\*.*?\*/", " ", sql, flags=re.S)
    sql = re.sub(r"--[^\n]*", "", sql)
    return DOLLAR_QUOTED.sub(lambda m: m[0] if re.search(r"\bDO\s*$", sql[:m.start()], re.I) else " ", sql)


def replay(repo: Path) -> tuple[dict[tuple[str, str], str], set[tuple[str, str]]]:
    """Where each table sits after every migration (table -> the migration that put it there), and every object
    name a domain schema has held, which tells an SQL reference from prose such as `talk.md`."""
    tables: dict[tuple[str, str], str] = {}
    objects: set[tuple[str, str]] = set()
    for path in sorted((repo / MIGRATIONS).glob("*.sql")):
        rel = path.relative_to(repo).as_posix()
        search = ["public"]  # each migration runs in a fresh session
        for m in DDL.finditer(executed_sql(path.read_text(encoding="utf-8"))):
            if m["path"]:
                search = [part.strip(" '\"").lower() for part in m["path"].split(",")]
            elif m["cname"]:
                name = qualified(m["cname"], search)
                objects.add(name)
                if m["ckind"].upper() == "TABLE":
                    tables[name] = rel
            elif m["aname"]:
                old = qualified(m["aname"], search, tables)
                new = (m["schema"].lower(), old[1]) if m["schema"] else (old[0], m["rename"].lower())
                objects.add(new)
                if m["akind"].upper() == "TABLE" and old in tables:
                    del tables[old]
                    tables[new] = rel
            elif m["dropped"]:
                for name in re.split(r"\s*,\s*", m["dropped"]):
                    tables.pop(qualified(name, search, tables), None)
            else:
                schema = m["dschema"].lower()
                for name in [t for t in tables if t[0] == schema]:
                    del tables[name]
    return tables, objects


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
                    if src[j + 1] != "\n":
                        buf.append(src[j + 1])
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


def expand_use(tree: str) -> list[str]:
    """`talk::{self, run::{Engine, Running}}` -> ['talk', 'talk::run::Engine', 'talk::run::Running']."""
    tree = re.sub(r"\s+", "", tree)
    brace = tree.find("{")
    if brace == -1:
        return [re.sub(r"::self$", "", tree)]
    prefix, body = tree[:brace], tree[brace + 1:tree.rindex("}")]
    items, depth, start = [], 0, 0
    for k, ch in enumerate(body):
        depth += ch == "{"
        depth -= ch == "}"
        if ch == "," and depth == 0:
            items.append(body[start:k])
            start = k + 1
    items.append(body[start:])
    out = []
    for item in filter(None, items):
        out += [prefix.rstrip(":") if sub == "self" else prefix + sub for sub in expand_use(item)]
    return out


def use_paths(code: str) -> list[tuple[int, str]]:
    """Every `crate::` path the code names, by offset: from `use` trees and written inline."""
    found, spans = [], []
    for m in USE_CRATE.finditer(code):
        end = code.index(";", m.end())
        tree = re.sub(r"\s+as\s+" + IDENT, "", code[m.end():end])
        found += [(m.start(), p) for p in expand_use(tree)]
        spans.append((m.start(), end))
    for m in CRATE_PATH.finditer(code):
        if not any(a <= m.start() < b for a, b in spans):
            found.append((m.start(), m[1]))
    return found


def rust_findings(repo: Path, objects: set[tuple[str, str]]) -> Counter:
    found: Counter = Counter()
    root = repo / SRC
    for path in sorted(root.rglob("*.rs")):
        rel_src = path.relative_to(root)
        owner = rel_src.parts[0].removesuffix(".rs")
        if owner not in DOMAINS or path.name == "tests.rs" or "tests" in rel_src.parts[:-1]:
            continue
        rel = path.relative_to(repo).as_posix()
        code, literals = lex(path.read_text(encoding="utf-8"))
        tests = test_items(code)

        def in_test(offset: int) -> bool:
            return any(a <= offset < b for a, b in tests)

        for offset, target in use_paths(code):
            domain = target.split("::")[0]
            if domain in DOMAINS and domain != owner and domain not in ARROWS[owner] and not in_test(offset):
                found[(rel, "use", "crate::" + target)] = 1
        for offset, text in literals:
            if in_test(offset) or not SQL_WORD.search(text):
                continue
            named = set()
            for m in QUALIFIED.finditer(text):
                schema, name = m[1].lower(), m[2].lower()
                if schema == owner or (schema, name) not in objects:
                    continue
                if WRITE_BEFORE.search(text[:m.start()]):
                    rule = "write"
                elif text[m.end():].lstrip().startswith("("):
                    rule = "call"
                else:
                    rule = "read"
                named.add((rel, rule, f"{schema}.{name}"))
            found.update(named)
    return found


def table_findings(tables: dict[tuple[str, str], str]) -> Counter:
    return Counter({(MIGRATIONS, "table", f"{s}.{t}"): 1 for (s, t) in tables if t in PLATFORM_TABLES and s in DOMAINS})


def findings(repo: Path) -> Counter:
    tables, objects = replay(repo)
    return rust_findings(repo, objects) + table_findings(tables)


def read_allowlist(path: Path) -> Counter:
    allowed: Counter = Counter()
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        fields = line.split("#", 1)[0].split()
        if not fields:
            continue
        if len(fields) not in (3, 4) or fields[1] not in RULES or (len(fields) == 4 and not fields[3].isdigit()):
            raise SystemExit(f"{path}:{number}: expected '<path> <{'|'.join(RULES)}> <target> [<count>]'")
        allowed[tuple(fields[:3])] += int(fields[3]) if len(fields) == 4 else 1
    return allowed


def entry(key: tuple[str, str, str], count: int) -> str:
    return " ".join(key) + (f" {count}" if count > 1 else "")


def shrink(path: Path, actual: Counter) -> None:
    """Lower or drop entries the code no longer has; never adds one."""
    kept = []
    for line in path.read_text(encoding="utf-8").splitlines():
        fields = line.split("#", 1)[0].split()
        if fields:
            key = tuple(fields[:3])
            count = min(int(fields[3]) if len(fields) == 4 else 1, actual.get(key, 0))
            if not count:
                continue
            line = entry(key, count)
        kept.append(line)
    path.write_text("\n".join(kept) + "\n", encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    ap.add_argument("--shrink", action="store_true", help="drop allowlist entries the code no longer has")
    args = ap.parse_args()
    allowlist = args.repo / ALLOWLIST
    actual = findings(args.repo)
    if args.shrink:
        shrink(allowlist, actual)
    allowed = read_allowlist(allowlist)
    new = actual - allowed
    gone = allowed - actual
    for key, count in sorted(new.items()):
        print(f"new crossing: {entry(key, count)}"
              + (f" (allowlist has {allowed[key]}, code has {actual[key]})" if allowed[key] else ""))
    for key, count in sorted(gone.items()):
        print(f"gone from the code, remove from {ALLOWLIST}: {entry(key, count)}")
    if new:
        print("A domain may reach another only along ARCHITECTURE.md's arrows and only through that domain's code, "
              "never its tables; shared-platform tables live in public. Call the owning domain's function instead.")
    if gone:
        print("Run `python3 scripts/ci/check_domain_boundaries.py --shrink`, so the removed crossing cannot return. "
              "A moved file is a new path: its entries move with it.")
    print(f"check_domain_boundaries: {sum(actual.values())} known crossing(s), {sum(new.values())} new, "
          f"{sum(gone.values())} gone")
    return 1 if new or gone else 0


if __name__ == "__main__":
    sys.exit(main())
