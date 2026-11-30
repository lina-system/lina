"""Every task the code hands to ``call_llm`` has an ``auxiliary.<task>`` default block (lina#760).

The auxiliary client reads ``auxiliary.<task>.*`` for any task name, but ``config set`` only
recognizes the tasks ``DEFAULT_CONFIG`` seeds, so a task without a block made
``config set auxiliary.<task>.model`` warn about a key that is read. This rule collects task names
from the call sites (literals, module constants, imported constants, ``call_llm(**kwargs)`` dicts,
and functions that forward a ``task`` parameter such as ``run_oneshot``) and reports a name with no
block, or a call site whose task name it cannot resolve.

    python -m scripts.code_health.aux_task_defaults   # also `python scripts/check --only aux-task-defaults`
"""

from __future__ import annotations

import ast
import os
import sys
from collections.abc import Iterable, Iterator
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LLM_CALLS = frozenset({"call_llm", "async_call_llm"})
# Test, benchmark and vendored trees define their own ``call_llm`` seams or never run in the product.
SKIP_DIRS = frozenset({"tests", "bench", "benchmarks", "benchmarking", "node_modules", "website"})
STRING_METHODS = frozenset({"strip", "lower"})
FORWARDED = "<forwarded>"

Module = tuple[str, ...]  # dotted module path as parts: ("agent", "oneshot")


def repo_sources(root: Path = REPO) -> dict[Module, str]:
    sources = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and not d.startswith(".")]
        for name in filenames:
            if name.endswith(".py"):
                path = Path(dirpath, name)
                sources[path.relative_to(root).with_suffix("").parts] = path.read_text(encoding="utf-8-sig")
    return sources


def _module_constants(tree: ast.Module) -> dict[str, str]:
    return {t.id: n.value.value for n in tree.body if isinstance(n, ast.Assign)
            and isinstance(n.value, ast.Constant) and isinstance(n.value.value, str)
            for t in n.targets if isinstance(t, ast.Name)}


def _imported_names(parts: Module, tree: ast.Module) -> dict[str, tuple[Module, str]]:
    """``from mod import NAME [as alias]`` anywhere in the module -> {alias: (module parts, NAME)}."""
    imported = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            base = parts[:len(parts) - node.level] if node.level else ()
            module = base + tuple(node.module.split(".")) if node.module else base
            for alias in node.names:
                imported[alias.asname or alias.name] = (module, alias.name)
    return imported


def _callee(call: ast.Call) -> str | None:
    return call.func.attr if isinstance(call.func, ast.Attribute) else getattr(call.func, "id", None)


def _calls(tree: ast.Module) -> Iterator[tuple[ast.FunctionDef | ast.AsyncFunctionDef | None, ast.Call]]:
    """(innermost enclosing function or None, call) for every call in the module."""
    def walk(node, func):
        for child in ast.iter_child_nodes(node):
            inner = child if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) else func
            if isinstance(child, ast.Call):
                yield inner, child
            yield from walk(child, inner)
    yield from walk(tree, None)


def _kwargs_dict_task(func, name: str) -> ast.expr | None:
    """``call_llm(**name)`` where ``name = {"task": ..., ...}`` in the same function."""
    for node in ast.walk(func) if func else ():
        targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
        if targets and isinstance(node.value, ast.Dict) and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            for key, value in zip(node.value.keys, node.value.values):
                if isinstance(key, ast.Constant) and key.value == "task":
                    return value
    return None


def _param(func, name: str) -> tuple[int | None, ast.expr | None] | None:
    """(positional index for callers, default expr) of parameter ``name`` of ``func``, or None."""
    if func is None:
        return None
    args = func.args
    positional = args.posonlyargs + args.args
    defaults = dict(zip([a.arg for a in positional[len(positional) - len(args.defaults):]], args.defaults))
    defaults.update({a.arg: d for a, d in zip(args.kwonlyargs, args.kw_defaults) if d is not None})
    bound = 1 if positional and positional[0].arg in ("self", "cls") else 0
    for i, a in enumerate(positional):
        if a.arg == name:
            return i - bound, defaults.get(name)
    if any(a.arg == name for a in args.kwonlyargs):
        return None, defaults.get(name)
    return None


@dataclass
class Scan:
    """Task names reaching ``call_llm``, following functions that forward a task parameter."""

    sources: dict[Module, str]
    names: dict[str, set[str]] = field(default_factory=dict)
    unresolved: list[str] = field(default_factory=list)
    forwarders: dict[str, tuple[str, int | None]] = field(default_factory=dict)
    trees: dict[Module, ast.Module] = field(default_factory=dict)

    def tree(self, parts: Module) -> ast.Module:
        if parts not in self.trees:
            self.trees[parts] = ast.parse(self.sources[parts]) if parts in self.sources else ast.Module(body=[])
        return self.trees[parts]

    def _name(self, name: str, scope, func) -> set[str]:
        param = _param(func, name)
        if param is not None:
            self.forwarders[func.name] = (name, param[0])
            return self.resolve(param[1], scope, None) if param[1] is not None else {FORWARDED}
        consts, imported = scope
        if name in consts:
            return {consts[name]}
        module, attr = imported.get(name, ((), ""))
        value = _module_constants(self.tree(module)).get(attr) if attr else None
        return {value} if value else set()

    def resolve(self, expr: ast.expr, scope, func) -> set[str]:
        """Task names an argument expression can take. A parameter of ``func`` makes ``func`` a
        forwarder: its callers are scanned too, and its default counts as a name."""
        if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
            return {expr.value} - {""}
        if isinstance(expr, ast.Name):
            return self._name(expr.id, scope, func)
        if isinstance(expr, ast.BoolOp):
            return set().union(*(self.resolve(v, scope, func) for v in expr.values))
        if isinstance(expr, ast.IfExp):
            return self.resolve(expr.body, scope, func) | self.resolve(expr.orelse, scope, func)
        if isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute) and expr.func.attr in STRING_METHODS:
            return self.resolve(expr.func.value, scope, func)
        return set()

    def task_argument(self, call: ast.Call, func, callee: str) -> ast.expr | None:
        if callee in LLM_CALLS:
            for kw in call.keywords:
                if kw.arg == "task":
                    return kw.value
                if kw.arg is None and isinstance(kw.value, ast.Name):
                    found = _kwargs_dict_task(func, kw.value.id)
                    if found is not None:
                        return found
            return None
        param, index = self.forwarders[callee]
        for kw in call.keywords:
            if kw.arg == param:
                return kw.value
        if index is not None and index < len(call.args) and not isinstance(call.args[index], ast.Starred):
            return call.args[index]
        return None

    def _visit(self, parts: Module, batch: set[str]) -> None:
        tree = self.tree(parts)
        scope = (_module_constants(tree), _imported_names(parts, tree))
        for func, call in _calls(tree):
            callee = _callee(call)
            if callee not in batch or (func is not None and func.name == callee):
                continue
            expr = self.task_argument(call, func, callee)
            if expr is None:
                continue
            site = f"{'/'.join(parts)}.py:{call.lineno}"
            found = self.resolve(expr, scope, func)
            if not found:
                self.unresolved.append(site)
            for name in found - {FORWARDED}:
                self.names.setdefault(name, set()).add(site)

    def run(self) -> Scan:
        targets, done = set(LLM_CALLS), set()
        while targets - done:
            batch = targets - done
            done |= batch
            # Only a module that names a target can call it; the text check spares parsing the rest.
            for parts in [p for p, text in self.sources.items() if any(name in text for name in batch)]:
                self._visit(parts, batch)
            targets |= set(self.forwarders)
        return self


def findings(sources: dict[Module, str], known: Iterable[str]) -> list[str]:
    """One line per call site whose task has no default block or cannot be resolved."""
    scan = Scan(sources).run()
    known = set(known)
    lines = [f"{site}: call_llm task {name!r} has no auxiliary.{name} block in hermes_cli/config_defaults.py"
             for name, sites in sorted(scan.names.items()) if name not in known for site in sorted(sites)]
    lines += [f"{site}: cannot resolve the call_llm task name; pass a literal or a module constant"
              for site in sorted(scan.unresolved)]
    return lines


def main() -> int:
    if not (REPO / "hermes_cli" / "config_defaults.py").is_file():
        print("aux-task-defaults: no hermes_cli/config_defaults.py in this tree; nothing to check")
        return 0  # fixture repos (tests/scripts) copy scripts/ alone
    sys.path.insert(0, str(REPO))
    from hermes_cli.config_defaults import DEFAULT_CONFIG

    problems = findings(repo_sources(), DEFAULT_CONFIG["auxiliary"])
    for line in problems:
        print(line)
    if problems:
        print(f"\n{len(problems)} call_llm task(s) without a default block: add an auxiliary.<task> block"
              " (`_aux(<timeout>)`) to DEFAULT_CONFIG so `config set auxiliary.<task>.*` recognizes it.")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
