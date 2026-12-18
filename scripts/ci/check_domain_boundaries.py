#!/usr/bin/env python3
"""Fail when lina-core code crosses a core domain boundary that is not already listed as known debt.

    python3 scripts/ci/check_domain_boundaries.py            # check the working tree
    python3 scripts/ci/check_domain_boundaries.py --shrink   # drop allowlist entries the code no longer has

ARCHITECTURE.md (Core domains) gives each domain its own code and schema.

- use: domain imports follow ARROWS, with memory also allowed to use talk::records. The node binary uses lina_core only through NODE_API.
- read / write / call: production SQL anywhere under lina-core/src may name domain objects only from the
  owning module. Only the platform owner may name its listed public tables.
- In migrations, check the latest definition of each domain function, procedure or view. Other domains' functions
  and public objects are allowed. Identify the definition by migration path and qualified name.

Migration coverage (static SQL, in filename and statement order):

- CREATE [OR REPLACE] FUNCTION and PROCEDURE, including trigger and event-trigger functions, SQL RETURN,
  BEGIN ATOMIC and quoted SQL/PLpgSQL bodies. CREATE TRIGGER attaches a function and does not define its body.
  CREATE [OR REPLACE] [RECURSIVE] VIEW and CREATE MATERIALIZED VIEW [IF NOT EXISTS] use their AS query.
- ALTER FUNCTION, PROCEDURE, ROUTINE, VIEW, MATERIALIZED VIEW and the ALTER TABLE form for views replay
  RENAME TO and SET SCHEMA. DROP accepts IF EXISTS, lists and routine input signatures. Attributes such
  as OWNER, trigger attachment, column renames and REFRESH do not change the checked body or identity.
- Each file starts at public. SET [LOCAL|SESSION], literal set_config and RESET change search_path.
  For unqualified creation, prefer the first non-public user schema. ALTER and DROP look up existing names
  in path order. Body table lookups use live relations and the path at declaration unless a routine SET
  overrides it (including FROM CURRENT and later ALTER settings). Rust queries still require qualified names.
- DO blocks expose direct DDL and literal EXECUTE/format text. No execution of branches, loops, substitutions,
  generated identifiers, runtime SQL, non-SQL languages or external code. No session/role defaults, temporary
  objects, caller-dependent paths, transaction rollback, savepoints or runtime path changes inside bodies.
- Outside scope: nested CREATE SCHEMA elements, whole-schema rename/drop, extensions, rules, aggregates,
  dependency cascades (including DROP OWNED), psql includes and catalog changes outside these files.
  Signature matching uses written input types and common aliases, without catalog type or %TYPE resolution.
  Relation matching covers ordinary query and DML positions, not full SQL scope, nested CTE shadowing,
  historical object bindings after table moves, or names encoded in strings such as regclass values.

Where tables end up once every migration has run is held by a test on a migrated store, not here: only Postgres knows
which statements of a migration ran.

Each finding has an identity that survives line moves: the file, the rule and the target (a Rust path or a
schema-qualified object), and for SQL the number of literals or definitions that name it. The allowlist holds
the debt that existed when the check began. The check fails on a finding the allowlist lacks or exceeds, so a new
crossing is caught even when an old one is removed in the same change, and on an allowlist entry the code no longer
has, except for entries marked `# permanent: reason`, which --shrink preserves.
"""

from __future__ import annotations

import argparse
import re
import sys
from collections import Counter
from pathlib import Path

from domain_sql import DOMAINS, IDENT, inventory, migration_findings, sql_references
from domain_sql_tokens import sql_tokens

ARROWS = {
    "talk": {"goals", "memory", "world", "permissions", "channels"},
    "goals": {"memory", "world", "permissions"},
    "memory": {"permissions", "channels"},
    "world": {"permissions"},
    "permissions": set(),
    "channels": {"talk", "memory", "permissions"},  # Only to start forgetting in talk and memory.
}
NODE_API = ("goals::contract", "nodes", "wire", "large_files",
            "permissions::keep::remote::Inventory", "permissions::keep::remote::Retention",
            "permissions::keep::remote::Operation", "permissions::keep::remote::Outcome")
# Shared-platform modules under crates/lina-core/src (ARCHITECTURE.md, core domain rules) and the `public` tables each
# owns. Only modules that hold their own tables are listed: this is table ownership, not new arrows.
PLATFORM = {
    "scheduler": {("public", "routines"), ("public", "fires")},
    "nodes": {("public", "nodes"), ("public", "node_asks"), ("public", "node_probes")},
}
SRC = "crates/lina-core/src"
ALLOWLIST = ".github/domain-boundary-allowlist.txt"
RULES = ("use", "read", "write", "call")
PERMANENT = "# permanent:"

CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
CFG_TEST = re.compile(r"#\[cfg\(test\)\]")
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


def use_paths(code: str, root: str) -> list[tuple[int, str]]:
    """Paths from the selected crate, both in `use` trees and written inline."""
    found, spans = [], []
    for m in re.finditer(rf"\buse\s+(?:::)?{root}\s*::", code):
        end = code.index(";", m.end())
        tree = re.sub(r"\s+as\s+" + IDENT, "", code[m.end():end])
        found += [(m.start(), p) for p in expand_use(tree)]
        spans.append((m.start(), end))
    for m in re.finditer(rf"\b{root}\s*::\s*((?:{IDENT}\s*::\s*)*{IDENT})", code):
        if not any(a <= m.start() < b for a, b in spans):
            found.append((m.start(), re.sub(r"\s+", "", m[1])))
    return found


def rust_findings(repo: Path, objects: set[tuple[str, str]]) -> Counter:
    found: Counter = Counter()
    root = repo / SRC
    owned = set().union(*PLATFORM.values())
    for path in sorted(root.rglob("*.rs")):
        rel_src = path.relative_to(root)
        owner = rel_src.parts[0].removesuffix(".rs")
        if path.name == "tests.rs" or "tests" in rel_src.parts[:-1]:
            continue
        foreign = objects | (owned - PLATFORM.get(owner, set()))
        rel = path.relative_to(repo).as_posix()
        code, literals = lex(path.read_text(encoding="utf-8"))
        tests = test_items(code)

        def in_test(offset: int) -> bool:
            return any(a <= offset < b for a, b in tests)

        if rel_src.parts[:2] == ("bin", "lina-node"):
            for offset, target in use_paths(code, "lina_core"):
                if not in_test(offset) and not any(target == p or target.startswith(p + "::") for p in NODE_API):
                    found[(rel, "use", "lina_core::" + target)] = 1
        elif owner in DOMAINS:
            for offset, target in use_paths(code, "crate"):
                domain = target.split("::")[0]
                if owner == "memory" and target.split("::")[:2] == ["talk", "records"]:
                    continue
                if domain in DOMAINS and domain != owner and domain not in ARROWS[owner] and not in_test(offset):
                    found[(rel, "use", "crate::" + target)] = 1
        for offset, text in literals:
            if not in_test(offset):
                found.update({(rel, rule, target) for rule, target in sql_references(sql_tokens(text), owner, foreign)})
    return found


def findings(repo: Path) -> Counter:
    catalog = inventory(repo)
    return rust_findings(repo, catalog.names) + migration_findings(catalog)


def read_allowlist(path: Path) -> tuple[Counter, Counter]:
    allowed: Counter = Counter()
    permanent: Counter = Counter()
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        fields = line.split("#", 1)[0].split()
        if not fields:
            continue
        if len(fields) not in (3, 4) or fields[1] not in RULES or (len(fields) == 4 and not fields[3].isdigit()):
            raise SystemExit(f"{path}:{number}: expected '<path> <{'|'.join(RULES)}> <target> [<count>]'")
        entries = permanent if PERMANENT in line else allowed
        entries[tuple(fields[:3])] += int(fields[3]) if len(fields) == 4 else 1
    return allowed, permanent


def entry(key: tuple[str, str, str], count: int) -> str:
    return " ".join(key) + (f" {count}" if count > 1 else "")


def shrink(path: Path, actual: Counter) -> None:
    """Lower or drop entries the code no longer has; never adds one."""
    kept = []
    remaining = actual.copy()
    for line in path.read_text(encoding="utf-8").splitlines():
        fields = line.split("#", 1)[0].split()
        if fields and PERMANENT not in line:
            key = tuple(fields[:3])
            count = min(int(fields[3]) if len(fields) == 4 else 1, remaining[key])
            if not count:
                continue
            remaining[key] -= count
            note = line.partition("#")[2]
            line = entry(key, count) + (f"  #{note}" if note else "")
        kept.append(line)
    path.write_text("\n".join(kept) + "\n", encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    ap.add_argument("--shrink", action="store_true", help="drop allowlist entries the code no longer has")
    args = ap.parse_args()
    allowlist = args.repo / ALLOWLIST
    actual = findings(args.repo)
    allowed, permanent = read_allowlist(allowlist)
    debt = actual - permanent
    if args.shrink:
        shrink(allowlist, debt)
        allowed &= debt
    gone = allowed - debt
    allowed += permanent
    new = actual - allowed
    for key, count in sorted(new.items()):
        print(f"new crossing: {entry(key, count)}"
              + (f" (allowlist has {allowed[key]}, code has {actual[key]})" if allowed[key] else ""))
    for key, count in sorted(gone.items()):
        print(f"gone from the code, remove from {ALLOWLIST}: {entry(key, count)}")
    if new:
        print("A domain may reach another only along ARCHITECTURE.md's arrows and only through that domain's code, "
              "never its tables. Call the owning domain's function instead.")
    if gone:
        print("Run `python3 scripts/ci/check_domain_boundaries.py --shrink`, so the removed crossing cannot return. "
              "A moved file is a new path: its entries move with it.")
    print(f"check_domain_boundaries: {sum(actual.values())} known crossing(s), {sum(new.values())} new, "
          f"{sum(gone.values())} gone")
    return 1 if new or gone else 0


if __name__ == "__main__":
    sys.exit(main())
