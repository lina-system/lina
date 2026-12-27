#!/usr/bin/env python3
"""Fail when lina-core code crosses a core domain boundary that is not already listed as known debt.

    python3 scripts/ci/check_domain_boundaries.py            # check the working tree
    python3 scripts/ci/check_domain_boundaries.py --shrink   # drop allowlist entries the code no longer has

ARCHITECTURE.md (Core domains) gives each domain its own code and schema.

- use: domain imports follow ARROWS, with memory also allowed to use talk::records and goals also allowed to use talk::goals.
  The node binary uses lina_core only through NODE_API.
- read / write / call: production SQL anywhere under lina-core/src may name domain objects only from the
  owning module. Only the platform owner may name its listed public tables.
- In migrations, check the latest definition of each domain function, procedure or view. Other domains' functions
  and public objects are allowed. Identify the definition by migration path and qualified name.

Rust coverage is lexical. Resolve grouped use trees, pub use, extern crate aliases, self/super/crate paths
and ordinary module files. Inspect written macro arguments, type paths and SQL literals. A glob is checked
at its import, since bare names after it require the compiler's export list. No macro expansion, generated
code, Cargo dependency renames, custom #[path] layouts, type inference or SQL assembled at runtime.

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
- Migration queries track FROM and USING lists, joined tables, LATERAL, subqueries, set operations and
  nested WITH scopes. Unqualified CTEs shadow read sources, never qualified names or DML targets.
  INSERT, UPDATE, DELETE and MERGE targets count as writes. Function calls are allowed. Table row types
  in signatures and PL/pgSQL %ROWTYPE declarations count as reads. Embedded static queries are scanned
  without executing PL/pgSQL. Rust SQL literals retain their separate qualified-object and call checks.
- The query scanner does not resolve procedural variables, dynamic EXECUTE in routines, general type
  casts, regclass strings, historical bindings after table moves, or PostgreSQL's full utility grammar.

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
import hashlib
import sys
from collections import Counter
from pathlib import Path

from domain_rust import RustPaths, lex, test_items
from domain_sql import DOMAINS, inventory, migration_findings, sql_references
from domain_sql_tokens import sql_tokens

ARROWS = {
    "talk": {"goals", "memory", "world", "permissions", "channels"},
    "goals": {"memory", "world", "permissions"},
    "memory": {"permissions", "channels", "capture"},
    "world": {"permissions"},
    "permissions": set(),
    "channels": {"talk", "memory", "permissions"},  # Only to start forgetting in talk and memory, and to have memory propose people after an intake.
    "capture": {"memory", "permissions"},  # In memory only to start a withdrawal.
}
NODE_API = ("goals::contract", "nodes", "wire", "http_client", "large_files",
            "permissions::keep::remote::Inventory", "permissions::keep::remote::Retention",
            "permissions::keep::remote::Operation", "permissions::keep::remote::Outcome")
# Shared-platform modules under core/src (ARCHITECTURE.md, core domain rules) and the `public` tables each
# owns. Only modules that hold their own tables are listed: this is table ownership, not new arrows.
PLATFORM = {
    "scheduler": {("public", "routines"), ("public", "fires")},
    "nodes": {("public", "nodes"), ("public", "node_asks"), ("public", "node_probes"),
              ("public", "machine_roster")},
    "storage_results": {("public", "storage_results")},
}
SRC = "core/src"
NODE_SRC = "services/node/src"
ALLOWLIST = ".github/domain-boundary-allowlist.txt"
RULES = ("use", "read", "write", "call")
PERMANENT = "# permanent:"


def rust_findings(repo: Path, objects: set[tuple[str, str]]) -> Counter:
    found: Counter = Counter()
    root = repo / SRC
    owned = set().union(*PLATFORM.values())
    node = RustPaths()
    # Stop at the public path of another domain, even if it re-exports an internal module.
    domains = {owner: RustPaths() for owner in DOMAINS}
    for path in sorted(root.rglob("*.rs")):
        rel_src = path.relative_to(root)
        owner = (
            rel_src.parts[1].removesuffix(".rs")
            if rel_src.parts[0] == "platform" and len(rel_src.parts) >= 2
            else rel_src.parts[0].removesuffix(".rs")
        )
        if path.name == "tests.rs" or "tests" in rel_src.parts[:-1]:
            continue
        foreign = objects | (owned - PLATFORM.get(owner, set()))
        rel = path.relative_to(repo).as_posix()
        code, literals = lex(path.read_text(encoding="utf-8"))
        tests = test_items(code)

        def in_test(offset: int) -> bool:
            return any(a <= offset < b for a, b in tests)

        for start, end in reversed(tests):
            code = code[:start] + " " * (end - start) + code[end:]
        if owner in DOMAINS:
            domains[owner].collect(rel, rel_src, code)
        for offset, text in literals:
            if not in_test(offset):
                found.update({(rel, rule, target) for rule, target in sql_references(sql_tokens(text), owner, foreign)})
    node_root = repo / NODE_SRC
    if node_root.is_dir():
        for path in sorted(node_root.rglob("*.rs")):
            rel_src = path.relative_to(node_root)
            if path.name == "tests.rs" or "tests" in rel_src.parts[:-1]:
                continue
            rel = path.relative_to(repo).as_posix()
            code, literals = lex(path.read_text(encoding="utf-8"))
            tests = test_items(code)

            def in_test(offset: int) -> bool:
                return any(a <= offset < b for a, b in tests)

            for start, end in reversed(tests):
                code = code[:start] + " " * (end - start) + code[end:]
            node.collect(rel, rel_src, code)
            for offset, text in literals:
                if not in_test(offset):
                    found.update({(rel, rule, target) for rule, target in sql_references(sql_tokens(text), "node", objects | owned)})
    for rel, target in node.targets("lina_core"):
        if not any(target == p or target.startswith(p + "::") for p in NODE_API):
            found[(rel, "use", "lina_core::" + target)] = 1
    for owner, paths in domains.items():
        for rel, target in paths.targets("crate"):
            domain = target.split("::")[0]
            if owner == "memory" and target.split("::")[:2] == ["talk", "records"]:
                continue
            if owner == "goals" and target.split("::")[:2] == ["talk", "goals"]:
                continue
            if domain in DOMAINS and domain != owner and domain not in ARROWS[owner]:
                found[(rel, "use", "crate::" + target)] = 1
    return found


def pinned_names() -> set[tuple[str, str]]:
    """Keep Rust SQL coverage after removal of storage/postgres/migrations.

    Generated at 2fa49eada47e1d248eda93511abf5953af4bbd08 through migration 0461
    by printing ".".join(pair) for each pair in sorted(domain_sql.inventory(repo).names).
    Include routines and historical names even when no current crossing names them.
    """
    path = Path(__file__).with_name("domain_sql_names.txt")
    text = path.read_text(encoding="utf-8")
    if hashlib.sha256(text.encode()).hexdigest() != "f013ec6593f952ce389a3051c28f38975ad6bafb8fc392b94c58bd0d43860f96":
        raise SystemExit(f"{path}: restore the complete SQL inventory from migration 0461")
    pairs = (line.split(".") for line in text.splitlines())
    return {(schema, name) for schema, name in pairs}


def findings(repo: Path) -> Counter:
    catalog = inventory(repo)
    return rust_findings(repo, pinned_names() | catalog.names) + migration_findings(catalog)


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
