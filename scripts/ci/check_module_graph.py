#!/usr/bin/env python3
"""Validate contracts/module-graph.json and cross-module dependencies (#2184).

    python3 scripts/ci/check_module_graph.py [--repo <checkout>]
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

GRAPH_PATH = "contracts/module-graph.json"
NODE_PATH = "apps/lina-node"
EXTERNAL_MODULES = frozenset({"agent-runtime", "cognition-engine", "storage", "toolbox", "world-engine"})
EXPECTED_MODULES = frozenset({
    "core",
    "agents",
    "agent-runtime",
    "cognition-engine",
    "world-engine",
    "storage",
    "apps",
    "services",
    "contracts",
    "toolbox",
})

_CARGO_MANIFESTS = (
    ("contracts", "contracts/masking/Cargo.toml"),
    ("core", "core/Cargo.toml"),
    ("storage", "storage/Cargo.toml"),
    ("cognition-engine", "cognition-engine/Cargo.toml"),
    ("agent-runtime", "agent-runtime/Cargo.toml"),
    ("apps", "apps/native/Cargo.toml"),
    ("services", "services/node/Cargo.toml"),
    ("services", "services/telegram/Cargo.toml"),
)
_SCRIPT_SCANS = (
    ("agent-runtime", "agent-runtime/lina", ("*.ts",)),
    ("apps", "apps/scripts", ("*.mjs", "*.ts")),
)
_IMPORT_RE = re.compile(
    r"""(?:import|export)\s+(?:type\s+)?(?:[^"'();]*?\s+from\s+)?["'](\.[^"']+)["']"""
    r"""|import\s*\(\s*["'](\.[^"']+)["']\s*\)"""
)


def _find_cycle(graph: dict[str, list[str]]) -> list[str] | None:
    state: dict[str, int] = {}
    stack: list[str] = []

    def dfs(node: str) -> list[str] | None:
        state[node] = 1
        stack.append(node)
        for dep in graph.get(node, ()):
            dep_state = state.get(dep, 0)
            if dep_state == 1:
                start = stack.index(dep)
                return [*stack[start:], dep]
            if dep_state == 0:
                found = dfs(dep)
                if found:
                    return found
        stack.pop()
        state[node] = 2
        return None

    for node in sorted(graph):
        if state.get(node, 0) == 0:
            cycle = dfs(node)
            if cycle:
                return cycle
    return None


def _module_for_path(repo: Path, target: Path, path_map: dict[str, str]) -> str | None:
    try:
        rel = target.resolve().relative_to(repo.resolve()).as_posix()
    except ValueError:
        return None
    top = rel.split("/", 1)[0]
    return path_map.get(top)


def _iter_cargo_path_deps(data: object) -> list[str]:
    paths: list[str] = []
    if not isinstance(data, dict):
        return paths
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        deps = data.get(section)
        if isinstance(deps, dict):
            for spec in deps.values():
                if isinstance(spec, dict) and isinstance(spec.get("path"), str):
                    paths.append(spec["path"])
    workspace = data.get("workspace")
    if isinstance(workspace, dict):
        deps = workspace.get("dependencies")
        if isinstance(deps, dict):
            for spec in deps.values():
                if isinstance(spec, dict) and isinstance(spec.get("path"), str):
                    paths.append(spec["path"])
    targets = data.get("target")
    if isinstance(targets, dict):
        for cfg in targets.values():
            paths.extend(_iter_cargo_path_deps(cfg))
    return paths


def _check_external_rules(crates: dict, external: object) -> list[str]:
    if not isinstance(external, dict):
        return [f"{GRAPH_PATH}: 'rust_external' must map package paths to allowed external packages"]
    errors: list[str] = []
    for path, names in external.items():
        if path not in crates:
            errors.append(f"{GRAPH_PATH}: rust_external names {path}, which is not in rust_crates")
        if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
            errors.append(f"{GRAPH_PATH}: rust_external for {path} must list package names")
        elif any(n.startswith("lina-") for n in names):
            errors.append(f"{GRAPH_PATH}: rust_external for {path} lists a local crate; use rust_crates")
    if external.get(NODE_PATH) != []:
        errors.append(f"{GRAPH_PATH}: rust_external must keep {NODE_PATH} as an empty list")
    return errors


def _check_dev_rules(crates: dict, dev: object) -> list[str]:
    """Check the crates that only the tests of a package may use."""
    if not isinstance(dev, dict):
        return [f"{GRAPH_PATH}: 'rust_dev_crates' must map package paths to crates that only their tests use"]
    errors: list[str] = []
    names = {Path(path).name for path in crates}
    for path, deps in dev.items():
        if path not in crates:
            errors.append(f"{GRAPH_PATH}: rust_dev_crates names {path}, which is not in rust_crates")
        if not isinstance(deps, list) or not all(isinstance(d, str) for d in deps):
            errors.append(f"{GRAPH_PATH}: rust_dev_crates for {path} must list crate names")
            continue
        for dep in deps:
            if dep not in names:
                errors.append(f"{GRAPH_PATH}: rust_dev_crates for {path} references unknown crate {dep}")
            elif dep in (crates.get(path) or ()):
                errors.append(f"{GRAPH_PATH}: {path} lists {dep} in both rust_crates and rust_dev_crates")
    return errors


def _check_rust_workspace(repo: Path, crates: object, external: object, dev: object) -> list[str]:
    """Check the replacement workspace separately from the ten product modules."""
    if not isinstance(crates, dict) or not crates:
        return [f"{GRAPH_PATH}: 'rust_crates' must map package paths to allowed dependencies"]

    errors = [*_check_external_rules(crates, external), *_check_dev_rules(crates, dev)]
    if errors:
        return errors
    allowed: dict[str, list[str]] = {}
    for path, deps in crates.items():
        if not isinstance(deps, list) or not all(isinstance(d, str) for d in deps):
            return [f"{GRAPH_PATH}: {path} must list allowed crate names"]
        allowed[Path(path).name] = deps
    for owner, deps in allowed.items():
        for dep in deps:
            if dep not in allowed:
                errors.append(f"{GRAPH_PATH}: {owner} references unknown crate {dep}")
    cycle = _find_cycle(allowed)
    if cycle:
        errors.append(f"{GRAPH_PATH}: crate cycle detected: {' -> '.join(cycle)}")

    # Cargo resolves aliases, workspace inheritance and target-specific dependencies.
    # --no-deps includes all declared edges without fetching or building any crates.
    result = subprocess.run(
        ["cargo", "metadata", "--format-version=1", "--no-deps", "--manifest-path", "crates/Cargo.toml"],
        cwd=repo, capture_output=True, text=True,
    )
    if result.returncode:
        return [*errors, f"crates/Cargo.toml: {result.stderr.strip()}"]
    packages = json.loads(result.stdout)["packages"]
    paths = {p["name"]: Path(p["manifest_path"]).parent for p in packages}
    for path in crates:
        if paths.get(Path(path).name) != repo / path:
            errors.append(f"{GRAPH_PATH}: expected workspace member {path} named {Path(path).name}")
    for package in packages:
        owner = package["name"]
        manifest = Path(os.path.relpath(package["manifest_path"], repo))
        member = manifest.parent.as_posix()
        if member not in crates:
            errors.append(f"{manifest}: declare {owner} in {GRAPH_PATH} under rust_crates")
        for dep in package["dependencies"]:
            target = dep["name"]
            if "path" not in dep and not target.startswith("lina-"):
                permitted = target in external.get(member, ())
            else:
                rules = allowed.get(owner, ())
                if dep["kind"] == "dev":
                    rules = [*rules, *dev.get(member, ())]
                permitted = target in rules and dep.get("path") == str(paths.get(target))
            if not permitted:
                errors.append(f"{manifest}: undeclared or forbidden dependency {owner} -> {target}")
    return errors


def check_repo(repo: Path) -> list[str]:
    graph_file = repo / GRAPH_PATH
    if not graph_file.is_file():
        return [f"{GRAPH_PATH}: file is missing"]
    try:
        data = json.loads(graph_file.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"{GRAPH_PATH}: invalid JSON: {exc}"]

    modules = data.get("modules")
    if not isinstance(modules, dict):
        return [f"{GRAPH_PATH}: 'modules' must be an object"]

    errors = _check_rust_workspace(repo.resolve(), data.get("rust_crates"), data.get("rust_external"),
                                   data.get("rust_dev_crates"))
    actual_names = frozenset(modules.keys())
    if actual_names != EXPECTED_MODULES:
        missing = sorted(EXPECTED_MODULES - actual_names)
        extra = sorted(actual_names - EXPECTED_MODULES)
        if missing:
            errors.append(f"{GRAPH_PATH}: missing module(s): {', '.join(missing)}")
        if extra:
            errors.append(f"{GRAPH_PATH}: unexpected module(s): {', '.join(extra)}")

    allowed: dict[str, list[str]] = {}
    path_map: dict[str, str] = {}
    for name, entry in sorted(modules.items()):
        if not isinstance(entry, dict):
            errors.append(f"{GRAPH_PATH}: module '{name}' must be an object")
            continue
        mod_path = entry.get("path")
        external = name in EXTERNAL_MODULES
        if entry.get("external", False) is not external:
            errors.append(f"{GRAPH_PATH}: module '{name}' must have external={external}")
        if external:
            # Keep recognizing edges to the former directory even when it is absent.
            path_map[name] = name
            if mod_path is not None:
                errors.append(f"{GRAPH_PATH}: external module '{name}' must have a null path")
        else:
            if mod_path != name:
                errors.append(f"{GRAPH_PATH}: module '{name}' must have path '{name}'")
            elif not (repo / mod_path).is_dir():
                errors.append(f"{GRAPH_PATH}: module '{name}' path '{mod_path}' does not exist")
            else:
                path_map[mod_path] = name
        deps = entry.get("allowed_dependencies")
        if not isinstance(deps, list) or not all(isinstance(d, str) for d in deps):
            errors.append(f"{GRAPH_PATH}: module '{name}' allowed_dependencies must be a list of strings")
            continue
        for dep in deps:
            if dep not in modules:
                errors.append(f"{GRAPH_PATH}: module '{name}' references unknown dependency '{dep}'")
        allowed[name] = deps

    cycle = _find_cycle(allowed)
    if cycle:
        errors.append(f"{GRAPH_PATH}: cycle detected: {' -> '.join(cycle)}")

    invariants = data.get("invariants", {})
    if invariants.get("agent_runtime_only_contracts"):
        runtime_deps = set(allowed.get("agent-runtime", ()))
        extra_runtime = sorted(runtime_deps - {"contracts"})
        if extra_runtime:
            errors.append(
                f"{GRAPH_PATH}: invariant violated: agent-runtime may depend only on contracts, "
                f"found {', '.join(extra_runtime)}"
            )
    isolated = list(invariants.get("isolated_group", ()))
    isolated_set = set(isolated)
    for mod in isolated:
        forbidden = sorted(set(allowed.get(mod, ())) & (isolated_set - {mod}))
        if forbidden:
            errors.append(
                f"{GRAPH_PATH}: invariant violated: '{mod}' may not depend on sibling(s) "
                f"{', '.join(forbidden)}"
            )

    # Check actual Cargo path dependencies against allowed_dependencies.
    for owner, manifest_rel in _CARGO_MANIFESTS:
        manifest = repo / manifest_rel
        if not manifest.is_file():
            continue
        parsed = tomllib.loads(manifest.read_text(encoding="utf-8"))
        for dep_path in _iter_cargo_path_deps(parsed):
            target = _module_for_path(repo, manifest.parent / dep_path, path_map)
            if target is None or target == owner:
                continue
            if target not in allowed.get(owner, ()):
                errors.append(
                    f"{manifest_rel}: undeclared or forbidden dependency {owner} -> {target} "
                    f"(via path '{dep_path}')"
                )

    # Check relative cross-module imports in runtime entrypoints and app scripts.
    for owner, dir_rel, patterns in _SCRIPT_SCANS:
        scan_dir = repo / dir_rel
        if not scan_dir.is_dir():
            continue
        for pattern in patterns:
            for file in sorted(scan_dir.glob(pattern)):
                text = file.read_text(encoding="utf-8")
                rel_file = file.relative_to(repo).as_posix()
                for match in _IMPORT_RE.finditer(text):
                    spec = match.group(1) or match.group(2)
                    target = _module_for_path(repo, file.parent / spec, path_map)
                    if target is None or target == owner:
                        continue
                    if target not in allowed.get(owner, ()):
                        errors.append(
                            f"{rel_file}: undeclared or forbidden import {owner} -> {target} "
                            f"(via '{spec}')"
                        )

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args(argv)
    errors = check_repo(args.repo.resolve())
    for error in errors:
        print(f"::error::{error}", file=sys.stderr)
    if errors:
        return 1
    print("check_module_graph: product modules and Rust crates acyclic; invariants and observed edges pass")
    return 0


if __name__ == "__main__":
    sys.exit(main())
