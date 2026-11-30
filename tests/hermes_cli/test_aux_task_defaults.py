"""Every task the code hands to ``call_llm`` has an ``auxiliary.<task>`` default block (#760).

The auxiliary client reads ``auxiliary.<task>.*`` for any task name, but ``config set`` only
recognizes the tasks DEFAULT_CONFIG seeds, so a task without a block made
``config set auxiliary.<task>.model`` warn about a key that is read. The task names come from the
call sites themselves (literals, module constants, and functions that forward a ``task``
parameter), so a new task cannot skip its block.
"""

import ast
import os
from pathlib import Path
from unittest.mock import patch

import pytest

from hermes_cli.config import DEFAULT_CONFIG, set_config_value

ROOT = Path(__file__).resolve().parents[2]
LLM_CALLS = ("call_llm", "async_call_llm")
# Test, benchmark and vendored trees define their own ``call_llm`` seams or never run in the product.
SKIP_DIRS = frozenset({"tests", "bench", "benchmarks", "benchmarking", "node_modules", "website"})
STRING_METHODS = ("strip", "lower")


def _sources():
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and not d.startswith(".")]
        for name in filenames:
            if name.endswith(".py"):
                path = Path(dirpath, name)
                yield path.relative_to(ROOT).with_suffix("").parts, path.read_text(encoding="utf-8")


def _module_constants(tree):
    return {t.id: n.value.value for n in tree.body if isinstance(n, ast.Assign)
            and isinstance(n.value, ast.Constant) and isinstance(n.value.value, str)
            for t in n.targets if isinstance(t, ast.Name)}


def _imported_names(parts, tree):
    """``from mod import NAME [as alias]`` anywhere in the module -> {alias: (module parts, NAME)}."""
    imported = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            base = parts[:len(parts) - node.level] if node.level else ()
            module = base + tuple(node.module.split(".")) if node.module else base
            for alias in node.names:
                imported[alias.asname or alias.name] = (module, alias.name)
    return imported


def _callee(call):
    return call.func.attr if isinstance(call.func, ast.Attribute) else getattr(call.func, "id", None)


def _calls(tree):
    """(innermost enclosing function or None, call) for every call in the module."""
    def walk(node, func):
        for child in ast.iter_child_nodes(node):
            inner = child if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) else func
            if isinstance(child, ast.Call):
                yield inner, child
            yield from walk(child, inner)
    yield from walk(tree, None)


def _kwargs_dict_task(func, name):
    """``call_llm(**name)`` where ``name = {"task": ..., ...}`` in the same function."""
    for node in ast.walk(func) if func else ():
        targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
        if targets and isinstance(node.value, ast.Dict) and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            for key, value in zip(node.value.keys, node.value.values):
                if isinstance(key, ast.Constant) and key.value == "task":
                    return value
    return None


def _param(func, name):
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


class _Scan:
    """Task names reaching ``call_llm``, following functions that forward a task parameter."""

    def __init__(self):
        self.sources = dict(_sources())
        self.trees: dict[tuple, ast.Module] = {}
        self.names: dict[str, set[str]] = {}
        self.unresolved: list[str] = []
        self.forwarders: dict[str, tuple[str, int | None]] = {}

    def tree(self, parts):
        if parts not in self.trees:
            self.trees[parts] = ast.parse(self.sources[parts]) if parts in self.sources else ast.Module(body=[])
        return self.trees[parts]

    def resolve(self, expr, scope, func):
        """Task names an argument expression can take. A parameter of ``func`` makes ``func`` a
        forwarder: its callers are scanned too, and its default counts as a name."""
        if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
            return {expr.value} - {""}
        if isinstance(expr, ast.Name):
            param = _param(func, expr.id)
            if param is not None:
                self.forwarders[func.name] = (expr.id, param[0])
                return self.resolve(param[1], scope, None) if param[1] is not None else {"<forwarded>"}
            consts, imported = scope
            if expr.id in consts:
                return {consts[expr.id]}
            module, name = imported.get(expr.id, ((), ""))
            value = _module_constants(self.tree(module)).get(name) if name else None
            return {value} if value else set()
        if isinstance(expr, ast.BoolOp):
            return set().union(*(self.resolve(v, scope, func) for v in expr.values))
        if isinstance(expr, ast.IfExp):
            return self.resolve(expr.body, scope, func) | self.resolve(expr.orelse, scope, func)
        if isinstance(expr, ast.Call) and isinstance(expr.func, ast.Attribute) and expr.func.attr in STRING_METHODS:
            return self.resolve(expr.func.value, scope, func)
        return set()

    def task_argument(self, call, func, callee):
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

    def run(self):
        targets, done = set(LLM_CALLS), set()
        while targets - done:
            batch = targets - done
            done |= batch
            # Only a module that names a target can call it; the text check spares parsing the rest.
            for parts in [p for p, text in self.sources.items() if any(name in text for name in batch)]:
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
                    for name in found - {"<forwarded>"}:
                        self.names.setdefault(name, set()).add(site)
            targets |= set(self.forwarders)
        return self


@pytest.fixture(scope="module")
def scan():
    return _Scan().run()


def test_every_call_llm_task_has_an_auxiliary_default_block(scan):
    assert "title_generation" in scan.names  # the scan reaches real call sites
    assert scan.unresolved == [], "pass call_llm a literal task name or a module constant"
    missing = {name: sorted(sites) for name, sites in scan.names.items() if name not in DEFAULT_CONFIG["auxiliary"]}
    assert missing == {}, "add an auxiliary.<task> block to hermes_cli/config_defaults.py"


def test_config_set_accepts_the_model_of_every_call_llm_task(scan, tmp_path, capsys):
    (tmp_path / ".env").touch()
    flagged = []
    with patch.dict(os.environ, {"HERMES_HOME": str(tmp_path)}):
        for name in sorted(scan.names):
            set_config_value(f"auxiliary.{name}.model", "some-model")
            out = capsys.readouterr()
            if "not a recognized config key" in out.out + out.err:
                flagged.append(name)
    assert flagged == []
