#!/usr/bin/env python3
"""Fail when a machine baseline cannot be explained, checked or put in start order (docs/core/machines.md).

    python3 scripts/ci/check_role_baselines.py [--dir <baselines>]

common.json applies to every machine, roles/<role>.json to a role and add_ons/<add-on>.json to an add-on. The kinds of
probe are not listed here: the reader in core/src/platform/nodes/baseline.rs refuses an unknown one.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

BASELINES = Path(__file__).resolve().parents[2] / "core/src/platform/nodes/baseline"
STATES = ("required", "optional", "forbidden")
SYSTEMS = ("linux", "macos")


def filled(value: object) -> bool:
    return isinstance(value, str) and bool(value.strip())


def item_faults(item: dict) -> list[str]:
    faults = []
    if not filled(item.get("why")):
        faults.append("has no why")
    check = item.get("check")
    probe = check.get("probe") if isinstance(check, dict) else None
    if not isinstance(probe, dict) or not filled(probe.get("kind")):
        faults.append("has no check")
    elif not isinstance(check.get("needs_join"), bool):
        faults.append("does not say whether its check needs a joined node (needs_join)")
    state = item.get("state")
    if state not in STATES:
        faults.append(f"has the state {state!r}, not one of {', '.join(STATES)}")
    elif state == "forbidden" and not isinstance(item.get("holds_data"), bool):
        faults.append("is forbidden and does not say whether it can hold data (holds_data)")
    elif state != "forbidden" and "holds_data" in item:
        faults.append("says holds_data, which only a forbidden item does")
    systems = item.get("os", list(SYSTEMS))
    if not isinstance(systems, list) or not systems or any(system not in SYSTEMS for system in systems):
        faults.append(f"has the os {systems!r}, not a list of {', '.join(SYSTEMS)}")
    return faults


def cycle(edges: dict[str, set[str]]) -> list[str] | None:
    done: set[str] = set()

    def visit(node: str, path: list[str]) -> list[str] | None:
        if node in path:
            return [*path[path.index(node):], node]
        if node in done:
            return None
        for target in sorted(edges.get(node, ())):
            if found := visit(target, [*path, node]):
                return found
        done.add(node)
        return None

    return next((found for node in sorted(edges) if (found := visit(node, []))), None)


def check(folder: Path) -> list[str]:
    lists = {
        path.relative_to(folder).as_posix(): json.loads(path.read_text(encoding="utf-8"))
        for path in sorted(folder.rglob("*.json"))
    }
    errors = [] if "common.json" in lists else ["common.json is missing"]
    ids: dict[str, set[str]] = {}
    for name, listed in lists.items():
        ids[name] = set()
        for i, item in enumerate(listed["items"]):
            if not filled(item.get("id")):
                errors.append(f"{name}: items[{i}] has no id")
                continue
            if item["id"] in ids[name]:
                errors.append(f"{name}: {item['id']} is listed twice")
            ids[name].add(item["id"])
            errors += [f"{name}: {item['id']} {fault}" for fault in item_faults(item)]

    # Every merged list takes its edges from this union, so a union without a cycle leaves none to any machine.
    edges: dict[str, set[str]] = {}
    outside_add_ons = set().union(*(found for name, found in ids.items() if not name.startswith("add_ons/")))
    in_add_ons: dict[str, str] = {}
    for name, listed in lists.items():
        known = ids[name] | ids.get("common.json", set())
        # `merged` follows the includes of a machine's roles, one level deep.
        if listed.get("includes") and not name.startswith("roles/"):
            errors.append(f"{name}: has includes, which only a role does")
        for role in listed.get("includes", []):
            included = f"roles/{role}.json"
            if included not in ids:
                errors.append(f"{name}: includes the unknown role {role}")
                continue
            known |= ids[included]
            if lists[included].get("includes"):
                errors.append(f"{name}: includes the role {role}, which has includes of its own")
        if name.startswith("add_ons/"):
            for found in sorted(ids[name]):
                if (first := in_add_ons.setdefault(found, name)) != name:
                    errors.append(f"{name}: {found} is also an item of {first}, and add-ons have no precedence")
            errors += [
                f"{name}: {found} is also an item of a role or of common.json, and add-ons have no precedence"
                for found in sorted(ids[name] & outside_add_ons)
            ]
        for item in listed["items"]:
            for target in item.get("after", []):
                if target in known:
                    edges.setdefault(item.get("id"), set()).add(target)
                else:
                    errors.append(f"{name}: {item.get('id')} starts after {target}, which this list does not have")
    if found := cycle(edges):
        errors.append(f"after goes in a circle: {' -> '.join(found)}")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dir", type=Path, default=BASELINES)
    errors = check(parser.parse_args().dir)
    for error in errors:
        print(error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
