"""Every task the code hands to ``call_llm`` has an ``auxiliary.<task>`` default block (lina#760).

The auxiliary client reads ``auxiliary.<task>.*`` for any task name, but ``config set`` only
recognizes the tasks ``DEFAULT_CONFIG`` seeds, so a task without a block made
``config set auxiliary.<task>.model`` warn about a key that is read.

The rule accepts a task name only in a form it can prove: a string literal, a module constant
(imported ones too), a parameter that every caller fills in one of these forms, or the ``task`` key
of a mapping built once as a dict display or ``dict(...)`` call and used only for that one call
(its name occurs twice in the function: the binding and the ``**name``). Any other form is reported
at its call site, which then needs a waiver on its line naming the task or tasks it passes,
``# aux-task: vision`` or ``# aux-task: title_generation, side_question``; each named task must have
a block too. A call whose task is chosen at run time carries ``# aux-task: * -- <why>`` (the
reason is required). A call with no task argument and no ``**`` passes no task. It is a guard
against forgetting, not against code written to get around it.

Inline waivers are the normal form; ``WAIVER_TABLE`` is only for vendored files and files a change
may not touch: per file, the number of unproven calls it covers and their tasks (checked the same
way), so a new unproven call there, or a new task, still fails the rule.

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
WAIVER = re.compile(r"# aux-task:\s*(?:(\*)\s*(?:—|--?)\s*\S|(\w+(?:\s*,\s*\w+)*))")
RUNTIME = "*"  # a waiver's names: the task is chosen at run time


@dataclass(frozen=True)
class TableWaiver:
    calls: int  # unproven call sites it covers in the file
    tasks: tuple[str, ...]  # the tasks those calls pass, or (RUNTIME,)
    why: str = ""  # required for a RUNTIME entry


WAIVER_TABLE: dict[str, TableWaiver] = {
    # Vendored lcm-x subtree (synced from upstream, never edited here): each call builds its kwargs and
    # then adds the model route, so the rule cannot prove the task.
    "plugins/context_engine/lcm-x/assertion_extraction.py": TableWaiver(1, ("assertion_extraction",)),
    "plugins/context_engine/lcm-x/escalation.py": TableWaiver(1, ("compression",)),
    "plugins/context_engine/lcm-x/expand_query_tools.py": TableWaiver(1, ("compression",)),
    "plugins/context_engine/lcm-x/extraction.py": TableWaiver(1, ("extraction",)),
    "plugins/context_engine/lcm-x/host_evidence.py": TableWaiver(1, ("evidence_selector",)),
    "plugins/context_engine/lcm-x/selective_compiler.py": TableWaiver(1, ("selective_evidence_selector",)),
    # Changed by another open pull request; move to an inline waiver once it lands.
    "tui_gateway/methods_session.py": TableWaiver(1, (RUNTIME,), "llm.oneshot RPC: the task comes from the"
                                                  " request, default title_generation"),
}
UNPROVEN = ast.Constant(value=...)  # task_argument: the call may pass a task the rule cannot prove

Module = tuple[str, ...]  # dotted module path as parts: ("agent", "oneshot")
Names = frozenset[str] | None  # task names a call passes; None when not proven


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


def _literal_mapping(node: ast.expr) -> list[tuple[str, ast.expr]] | None:
    """(key, value) pairs of a dict display or ``dict(k=v, ...)`` call with constant keys, else None."""
    if isinstance(node, ast.Dict) and all(isinstance(k, ast.Constant) for k in node.keys):
        return [(k.value, v) for k, v in zip(node.keys, node.values)]
    if isinstance(node, ast.Call) and getattr(node.func, "id", None) == "dict" and not node.args \
            and all(kw.arg for kw in node.keywords):
        return [(kw.arg, kw.value) for kw in node.keywords]
    return None


def _used_once_mapping(value: ast.expr, func) -> list[tuple[str, ast.expr]] | None:
    """The literal mapping ``**value`` unpacks, when it is inline or bound once to a name that occurs
    only twice in ``func`` (that binding and this ``**name``); else None."""
    if not isinstance(value, ast.Name):
        return _literal_mapping(value)
    if func is None or sum(isinstance(n, ast.Name) and n.id == value.id for n in ast.walk(func)) != 2:
        return None
    binding = next((n for n in ast.walk(func) if isinstance(n, ast.Assign) and len(n.targets) == 1
                    and isinstance(n.targets[0], ast.Name) and n.targets[0].id == value.id), None)
    return _literal_mapping(binding.value) if binding else None


@dataclass
class Scan:
    """Task names reaching ``call_llm``, following functions that forward a task parameter."""

    sources: dict[Module, str]
    names: dict[str, set[str]] = field(default_factory=dict)
    unproven: list[str] = field(default_factory=list)
    # function name -> (parameter, positional index, names its default passes)
    forwarders: dict[str, tuple[str, int | None, Names]] = field(default_factory=dict)
    trees: dict[Module, ast.Module] = field(default_factory=dict)

    def tree(self, parts: Module) -> ast.Module:
        if parts not in self.trees:
            self.trees[parts] = ast.parse(self.sources[parts]) if parts in self.sources else ast.Module(body=[])
        return self.trees[parts]

    def resolve(self, expr: ast.expr | None, scope, func) -> Names:
        """Names a task expression passes; a parameter of ``func`` makes ``func`` a forwarder whose
        callers are judged instead (empty set here)."""
        if expr is None or isinstance(expr, ast.Constant) and expr.value in (None, ""):
            return frozenset()
        if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
            return frozenset({expr.value})
        if not isinstance(expr, ast.Name):
            return None
        param = _param(func, expr.id)
        if param is not None:
            self.forwarders[func.name] = (expr.id, param[0], self.resolve(param[1], scope, None))
            return frozenset()
        consts, imported = scope
        module, attr = imported.get(expr.id, ((), ""))
        value = consts.get(expr.id) or (_module_constants(self.tree(module)).get(attr) if attr else None)
        return frozenset({value}) if value else None

    def task_argument(self, call: ast.Call, func, callee: str) -> ast.expr | None:
        """The task expression ``call`` passes, None when it passes none, UNPROVEN when unknowable."""
        param, index, _default = ("task", 0, None) if callee in LLM_CALLS else self.forwarders[callee]
        for kw in call.keywords:
            if kw.arg == param:
                return kw.value
        for i, arg in enumerate(call.args[:index + 1] if index is not None else ()):
            if isinstance(arg, ast.Starred):
                return UNPROVEN
            if i == index:
                return arg
        unpacked = [kw.value for kw in call.keywords if kw.arg is None]
        if not unpacked:
            return None
        mapping = _used_once_mapping(unpacked[0], func) if len(unpacked) == 1 else None
        return UNPROVEN if mapping is None else dict(mapping).get(param)

    def _visit(self, parts: Module, batch: set[str]) -> None:
        tree = self.tree(parts)
        lines = self.sources[parts].splitlines()
        scope = (_module_constants(tree), _imported_names(parts, tree))
        for func, call in _calls(tree):
            callee = _callee(call)
            if callee not in batch or (func is not None and func.name == callee):
                continue
            site = f"{'/'.join(parts)}.py:{call.lineno}"
            expr = self.task_argument(call, func, callee)
            if expr is UNPROVEN:
                names = None
            elif expr is None:  # the callee's default applies
                names = self.forwarders[callee][2] if callee in self.forwarders else frozenset()
            else:
                names = self.resolve(expr, scope, func)
            waiver = WAIVER.search(lines[call.lineno - 1])
            if waiver:
                names = frozenset() if waiver.group(1) else frozenset(re.split(r"\s*,\s*", waiver.group(2)))
            if names is None:
                self.unproven.append(site)
            for name in names or ():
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


def findings(sources: dict[Module, str], known: Iterable[str], table: dict[str, TableWaiver]) -> list[str]:
    """One line per call site whose task has no default block or cannot be proven, and per table entry
    whose file's count of unproven calls differs from it."""
    scan = Scan(sources).run()
    known = set(known)
    per_file: dict[str, list[str]] = {}
    for site in scan.unproven:
        per_file.setdefault(site.rsplit(":", 1)[0], []).append(site)
    lines = []
    for path, entry in sorted(table.items()):
        sites = per_file.pop(path, [])
        if len(sites) != entry.calls or (entry.tasks == (RUNTIME,) and not entry.why.strip()):
            lines.append(f"{path}: {len(sites)} unproven call_llm call(s), WAIVER_TABLE lists {entry.calls}"
                         " (a RUNTIME entry needs its why); update the entry")
        for name in set(entry.tasks) - {RUNTIME}:
            scan.names.setdefault(name, set()).add(f"{path} (WAIVER_TABLE)")
    scan.unproven = [site for sites in per_file.values() for site in sites]
    lines += [f"{site}: call_llm task {name!r} has no auxiliary.{name} block in hermes_cli/config_defaults.py"
             for name, sites in sorted(scan.names.items()) if name not in known for site in sorted(sites)]
    lines += [f"{site}: cannot prove the call_llm task name; pass a literal or a module constant, or name"
              " the task(s) in a waiver on the call's line: `# aux-task: <task>[, <task>]`, or"
              " `# aux-task: * -- <why>` for a task chosen at run time"
              for site in sorted(scan.unproven)]
    return lines


def main() -> int:
    if not (REPO / "hermes_cli" / "config_defaults.py").is_file():
        print("aux-task-defaults: no hermes_cli/config_defaults.py in this tree; nothing to check")
        return 0  # fixture repos (tests/scripts) copy scripts/ alone
    sys.path.insert(0, str(REPO))
    from hermes_cli.config_defaults import DEFAULT_CONFIG

    problems = findings(repo_sources(), DEFAULT_CONFIG["auxiliary"], WAIVER_TABLE)
    for line in problems:
        print(line)
    if problems:
        print(f"\n{len(problems)} call_llm site(s) to fix: give each task an auxiliary.<task> block"
              " (`_aux(<timeout>)`) in DEFAULT_CONFIG so `config set auxiliary.<task>.*` recognizes it.")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
