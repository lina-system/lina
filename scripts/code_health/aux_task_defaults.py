"""Every task the code hands to ``call_llm`` has an ``auxiliary.<task>`` default block (lina#760).

The auxiliary client reads ``auxiliary.<task>.*`` for any task name, but ``config set`` only
recognizes the tasks ``DEFAULT_CONFIG`` seeds, so a task without a block made
``config set auxiliary.<task>.model`` warn about a key that is read. This rule collects task names
from the call sites (literals, module constants, imported constants, ``call_llm(**kwargs)`` mappings
built inline, in a local or by a helper of the same module, and functions that forward a ``task``
parameter such as ``run_oneshot``) and reports a name with no block, or a call site that may pass a
task it cannot resolve (``**opaque``, ``*args``). A call whose task is chosen at run time and checked
elsewhere is waived with ``# aux-task: dynamic -- <why>`` on its line or the line above.

    python -m scripts.code_health.aux_task_defaults   # also `python scripts/check --only aux-task-defaults`
"""

from __future__ import annotations

import ast
import os
import re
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
# A call whose task is chosen at run time and checked elsewhere carries this marker with its reason,
# on its line or the line above: ``# aux-task: dynamic -- <why>``.
WAIVER = re.compile(r"# aux-task: dynamic\s*(?:—|--?)\s*\S")
# task_argument's verdict for a call that may pass a task the rule cannot see (``**opaque``, ``*args``).
UNSUPPORTED = ast.Constant(value=None)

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


def _waived(lines: list[str], lineno: int) -> bool:
    return any(WAIVER.search(lines[n - 1]) for n in (lineno, lineno - 1) if 0 < n <= len(lines))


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


def _mapping_items(node: ast.expr) -> list[tuple[str | None, ast.expr]] | None:
    """(key, value) pairs of a dict display or ``dict(k=v, ...)`` call; key None for ``**x``."""
    if isinstance(node, ast.Dict):
        return [(k.value if isinstance(k, ast.Constant) else None if k is None else "<expr>", v)
                for k, v in zip(node.keys, node.values)]
    if isinstance(node, ast.Call) and getattr(node.func, "id", None) == "dict" and not node.args:
        return [(kw.arg, kw.value) for kw in node.keywords]
    return None


def _stores_key(func, key_name: str) -> bool:
    """``func`` assigns ``x[key_name] = ...`` somewhere (a mapping may get the key after it is built)."""
    return any(isinstance(n, ast.Subscript) and isinstance(n.ctx, ast.Store) and isinstance(n.slice, ast.Constant)
               and n.slice.value == key_name for n in ast.walk(func)) if func else False


def _mapping_task(node: ast.expr, owner, key_name: str) -> ast.expr | None:
    """Task in a mapping built by ``owner``: its expression, None when the mapping has no such key,
    or UNSUPPORTED when the rule cannot see every key."""
    items = _mapping_items(node)
    if items is None:
        return UNSUPPORTED
    for key, value in items:
        if key == key_name:
            return value
    hidden = any(key is None or key == "<expr>" for key, _ in items) or _stores_key(owner, key_name)
    return UNSUPPORTED if hidden else None


def _binding(func, name: str) -> tuple[ast.expr, int | None] | None:
    """(value, tuple position or None) that ``name = value`` / ``name, _ = value`` binds in ``func``."""
    for node in ast.walk(func) if func else ():
        targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
        for target in targets:
            if isinstance(target, ast.Name) and target.id == name and node.value is not None:
                return node.value, None
            if isinstance(target, ast.Tuple):
                for i, elt in enumerate(target.elts):
                    if isinstance(elt, ast.Name) and elt.id == name:
                        return node.value, i
    return None


def _helper(tree: ast.Module, call: ast.expr):
    """The function or method of this module that ``call`` (``f(...)``, ``self.f(...)``) invokes."""
    if not isinstance(call, ast.Call):
        return None
    name = call.func.id if isinstance(call.func, ast.Name) else (
        call.func.attr if isinstance(call.func, ast.Attribute) and getattr(call.func.value, "id", "") in ("self", "cls")
        else None)
    return next((n for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
                 and n.name == name), None) if name else None


def _helper_task(helper, position: int | None, key_name: str) -> ast.expr | None:
    """Task in the mapping every ``return`` of ``helper`` builds (element ``position`` of a tuple)."""
    found: list[ast.expr] = []
    returns = [n.value for n in ast.walk(helper) if isinstance(n, ast.Return) and n.value is not None]
    for value in returns or [None]:
        if position is not None:
            value = value.elts[position] if isinstance(value, ast.Tuple) and position < len(value.elts) else None
        if isinstance(value, ast.Name):  # ``kwargs = {...}; return temperature, kwargs``
            bound = _binding(helper, value.id)
            value = bound[0] if bound and bound[1] is None else None
        task = UNSUPPORTED if value is None else _mapping_task(value, helper, key_name)
        if task is UNSUPPORTED:
            return UNSUPPORTED
        if task is not None:
            found.append(task)
    return None if not found else found[0] if len(found) == 1 else ast.BoolOp(op=ast.Or(), values=found)


def _unpacked_task(value: ast.expr, func, tree: ast.Module, key_name: str) -> ast.expr | None:
    """Task passed through ``**value``: a mapping built inline, bound to a local name, or returned
    by a helper of this module. None when it carries no such key, UNSUPPORTED when unknowable."""
    if not isinstance(value, ast.Name):
        return _mapping_task(value, func, key_name)
    bound = _binding(func, value.id)
    if bound is None:
        return UNSUPPORTED
    source, position = bound
    helper = _helper(tree, source)
    if helper is not None:
        return _helper_task(helper, position, key_name)
    return UNSUPPORTED if position is not None else _mapping_task(source, func, key_name)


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
    # Functions that pass a parameter on as ``call_llm(**param)``: their callers' mapping is judged.
    mapping_forwarders: set[str] = field(default_factory=set)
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

    def task_argument(self, call: ast.Call, func, callee: str, tree: ast.Module) -> ast.expr | None:
        """The task expression ``call`` passes, None when it passes none (the callee's default
        applies), or UNSUPPORTED when an unpacking may pass one the rule cannot see."""
        # call_llm / async_call_llm take ``task`` as their first positional parameter.
        param, index = ("task", 0) if callee in LLM_CALLS else self.forwarders[callee]
        if callee in self.mapping_forwarders:
            arg = self._argument(call, param, index)
            return None if arg is None else UNSUPPORTED if arg is UNSUPPORTED else self._unpacked(arg, func, tree)
        hidden = False
        for kw in call.keywords:
            if kw.arg is None:
                found = self._unpacked(kw.value, func, tree)
                if found is UNSUPPORTED:
                    hidden = True
                elif found is not None:
                    return found
        arg = self._argument(call, param, index)
        return UNSUPPORTED if arg is None and hidden else arg

    @staticmethod
    def _argument(call: ast.Call, param: str, index: int | None) -> ast.expr | None:
        """The expression bound to ``param`` (by keyword or at ``index``), UNSUPPORTED behind ``*args``."""
        for kw in call.keywords:
            if kw.arg == param:
                return kw.value
        for i, arg in enumerate(call.args[:index + 1] if index is not None else ()):
            if isinstance(arg, ast.Starred):
                return UNSUPPORTED
            if i == index:
                return arg
        return None

    def _unpacked(self, value: ast.expr, func, tree: ast.Module) -> ast.expr | None:
        """``_unpacked_task``, plus: a mapping that is a parameter of ``func`` makes ``func`` a mapping
        forwarder, so its callers' mappings are judged instead."""
        param = _param(func, value.id) if isinstance(value, ast.Name) else None
        if param is None:
            return _unpacked_task(value, func, tree, "task")
        self.forwarders[func.name] = (value.id, param[0])
        self.mapping_forwarders.add(func.name)
        return None

    def _visit(self, parts: Module, batch: set[str]) -> None:
        tree = self.tree(parts)
        lines = self.sources[parts].splitlines()
        scope = (_module_constants(tree), _imported_names(parts, tree))
        for func, call in _calls(tree):
            callee = _callee(call)
            if callee not in batch or (func is not None and func.name == callee):
                continue
            expr = self.task_argument(call, func, callee, tree)
            if expr is None or _waived(lines, call.lineno):
                continue
            site = f"{'/'.join(parts)}.py:{call.lineno}"
            found = set() if expr is UNSUPPORTED else self.resolve(expr, scope, func)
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
        print(f"\n{len(problems)} call_llm site(s) to fix: add an auxiliary.<task> block (`_aux(<timeout>)`) to"
              " DEFAULT_CONFIG so `config set auxiliary.<task>.*` recognizes it, or pass the task so this"
              " rule can read it (a run-time task checked elsewhere: `# aux-task: dynamic -- <why>`).")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
