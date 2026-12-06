#!/usr/bin/env python3
"""Classify a PR's changed files into CI work lanes.

Reads newline-separated changed paths on stdin and writes ``key=value`` booleans (one per lane)
to ``$GITHUB_OUTPUT`` and stdout, for the ``detect-changes`` composite action. A pull request and
a merge-queue entry both follow their diff. An empty diff fails open: every lane is on.

Lanes:

* ``python``       — the Linux Python suite and its checks. A denylist: off only when every path
  is prose, a frontend package, nix or docker meta, the Rust core, the store, or a ``.github/``
  file other than ``ci.yml`` and the composite actions (:func:`_py_irrelevant`).
* ``scan``         — supply-chain scan (Python files, ``.pth``, setup hooks).
* ``deps``         — pyproject.toml dependency bounds check.
* ``uv_lock``      — PM project-lock check (``pyproject.toml`` / ``uv.lock``).
* ``helper``       — the LINA Helper macOS job (``helper/``).
* ``macos``        — the Rust tests on macOS (:func:`macos_lane`).
* ``macos_python`` — the macOS-marked Python tests (:func:`macos_python_lane`).
* ``ci_scripts``   — CI's own script tests (``tests/ci/``).
* ``core``         — the Rust tests on Linux (:func:`core_lane`): any path outside ``app/``.
* ``app``          — the app's jobs (:func:`app_lane`): ``app/``, or a schema file under ``docs/api/`` its
  types are generated from.
* ``parity``       — the parity tests against the built Rust binaries (:func:`parity_tests`): one of
  the three crates they run changed, or the diff selects one of their files (:func:`selected_tests`).

A ``.github/`` change also turns ``scan``, ``deps``, ``uv_lock``, ``helper``, ``macos``,
``ci_scripts`` and ``app`` on.

``head_diff`` is not a lane: the changed paths, one per line, when a pull request head runs only
the Linux test files its diff selects (:func:`selected_tests`). Empty, the shards run the full
suite: on every other event, with the ``dev-red-fix`` label, for an empty diff, or for a change
:data:`_FULL_SUITE_PATHS` or a non-test file under ``tests/`` covers. A selection with no test
file turns ``python`` off, so no shard starts.
"""

from __future__ import annotations

import ast
import functools
import importlib.util
import json
import os
import posixpath
import subprocess
import sys
from pathlib import Path

# The app (TypeScript, with its own Rust workspace in app/native): its jobs alone build and test it.
_APP = "app/"
_FRONTEND = ("ui-tui/", "web/", "apps/")  # TS typecheck-matrix packages
_ROOT_NPM = {"package.json", "package-lock.json"}  # shifts every package's tree
_DOCKER_META = ("docker/", "Dockerfile", ".dockerignore") # docker setup
_NIX_PATHS = ("nix/",) # nix files
_NIX_FILES = {"flake.nix", "flake.lock"} # base nix files
# The Rust core: cargo reads these, no Python test does.
_RUST_FILENAMES = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deny.toml"}
# The store is the Rust core's: its tests check the migrations on a migrated store (#1763).
_STORE = "services/store/"
# Prose/frontend trees that can't touch Python. skills/ is excluded on purpose: the skill-doc
# tests read it, so a doc-looking edit there can still break Python.
_PY_SKIP = ("docs/", "website/", _APP) + _FRONTEND
# Published artifacts that live under website/ but that Python asserts about.
# The OAuth Client ID Metadata Document is cross-checked against the pinned
# callback ports in tools/mcp_oauth.py, so editing it alone must still run the
# Python lane — otherwise dropping a redirect URI goes green here and breaks
# every CIMD login on main.
# website/docs/ and website/scripts/ are asserted about the same way. The docs
# tree generates llms.txt — the index every LLM (Hermes included, via the
# hermes-agent skill) reads to learn what Hermes can do — and
# tests/website/test_generate_llms_txt.py holds every page to appearing in it.
# Skipping Python on a docs-only PR is how the index drifted to 53% coverage.
_PY_RELEVANT_SITE = (
    "website/static/oauth/",
    "website/docs/",
    "website/scripts/",
)
# Cross-language contract files: data committed under a frontend tree that a
# pytest pins against the Python side (emitter inventory, command registry).
# Editing only the JSON in an apps/-only PR would otherwise skip the one test
# that can catch the drift, so these force the Python lane too.
_PY_RELEVANT_CONTRACT_FILES = {
    # tests/tui_gateway/test_show_reasoning_display_gate.py (card-tool names vs the gateway lifecycle set)
    "apps/desktop/src/lib/tool-render-class.ts",
}

# Supply-chain scan: files that can execute code at install/import time.
_HELPER_PATHS = ("helper/",)
_SCAN_EXTS = (".py", ".pth")
_SCAN_FILES = {"setup.cfg", "pyproject.toml"}

# What tests/ci/ asserts about.
_CI_SCRIPT_PATHS = ("tests/ci/", "scripts/ci/", ".github/")
_CI_SCRIPT_FILES = {"hermes_cli/codex_review_gate.py"}

# A pull request with this label runs the macOS tests, whatever it touches: a fix for a red dev
# must prove itself on macOS before it merges, not after (#86).
DEV_RED_FIX_LABEL = "dev-red-fix"
_REPO_ROOT = Path(__file__).resolve().parents[2]


def _is_docs(p: str) -> bool:
    if p.startswith(("skills/", "optional-skills/")):
        return False
    return p.endswith((".md", ".mdx")) or p.startswith("docs/") or p.startswith("LICENSE")


def _is_nix(p: str) -> bool:
    return p.startswith(_NIX_PATHS) or p in _NIX_FILES


def _is_rust(p: str) -> bool:
    return p.startswith("crates/") or p.endswith(".rs") or posixpath.basename(p) in _RUST_FILENAMES


def _is_other_ci(p: str) -> bool:
    """A ``.github/`` file that cannot change how the Python suite runs."""
    return (p.startswith(".github/") and not p.startswith(".github/actions/")
            and p != ".github/workflows/ci.yml")


def _py_irrelevant(p: str) -> bool:
    if p.startswith(_PY_RELEVANT_SITE) or p in _PY_RELEVANT_CONTRACT_FILES:
        return False
    return (
        _is_docs(p)
        or p in _ROOT_NPM
        or p.startswith(_PY_SKIP)
        or p.startswith(_DOCKER_META)
        or _is_nix(p)
        or _is_rust(p)
        or p.startswith(_STORE)
        or _is_other_ci(p)
    )


def _is_scan(p: str) -> bool:
    return p.endswith(_SCAN_EXTS) or p in _SCAN_FILES


def classify(files: list[str]) -> dict[str, bool]:
    """Map changed paths to ``{lane: should_run}``."""
    files = [f.strip() for f in files if f.strip()]
    every = not files
    wide = every or any(f.startswith(".github/") for f in files)
    return {
        "python": every or any(not _py_irrelevant(f) for f in files),
        "scan": wide or any(_is_scan(f) for f in files),
        "deps": wide or "pyproject.toml" in files,
        "uv_lock": wide or any(f in ("pyproject.toml", "uv.lock") for f in files),
        # LINA: helper/macos (LINA Helper) runs its Swift and native checks on macOS.
        "helper": wide or any(f.startswith(_HELPER_PATHS) for f in files),
        # main() replaces these two with macos_lane() and macos_python_lane(), which read the tree.
        "macos": wide,
        "macos_python": every,
        "ci_scripts": every or any(
            f.startswith(_CI_SCRIPT_PATHS) or f in _CI_SCRIPT_FILES for f in files),
        "core": core_lane(files),
        "app": app_lane(files),
        # main() turns this on too when the diff selects a parity test file.
        "parity": every or any(f.startswith(_PARITY_CRATES) for f in files),
    }


_MACOS_PREFIXES = ("helper/", "crates/lina-turn-host/", ".github/", "rust-toolchain.toml")
_MACOS_NAME_TOKENS = ("macos", "darwin", "launchd", "keychain")


def _macos_path(path: str) -> bool:
    if path.startswith(_APP):
        return False
    if path.startswith(_MACOS_PREFIXES):
        return True
    lowered = path.lower()
    return any(token in lowered for token in _MACOS_NAME_TOKENS)


def _macos_not_linux_tests(root: Path) -> set[str]:
    """Test files with one ``platforms()`` call that runs on macOS and not on Linux.

    Each call is judged alone, so a file that also has a Linux call still counts.
    ``spec_hosts`` is the real host set. ``file_gates_on`` treats a negated spec as
    every lane, so it cannot answer "not on Linux".
    """
    spec = importlib.util.spec_from_file_location(
        "list_os_marked_tests", Path(__file__).with_name("list_os_marked_tests.py"))
    if spec is None or spec.loader is None:
        raise ImportError("Failed to load list_os_marked_tests.py")
    marked = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(marked)
    found: set[str] = set()
    for path in marked.find_marked_files("macos", root / "tests"):
        text = path.read_text(encoding="utf-8-sig", errors="replace")
        for call in marked._PLATFORMS_CALL.finditer(text):
            hosts: set[str] = set()
            for item in marked._QUOTED.findall(call.group(1)):
                hosts.update(marked.spec_hosts(item.strip().lower()))
            if "macos" in hosts and "linux" not in hosts:
                found.add(path.relative_to(root).as_posix())
                break
    return found


def core_lane(files: list[str]) -> bool:
    """Whether the diff runs the Rust tests on Linux: a path outside ``app/``, or an empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return not files or any(not f.startswith(_APP) for f in files)


def app_lane(files: list[str]) -> bool:
    """Whether the diff runs the app's jobs: a path under ``app/``, a schema file under ``docs/api/``
    (the app's committed types are generated from them), a ``.github/`` file, or an empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return not files or any(
        f.startswith((_APP, ".github/")) or (f.startswith("docs/api/") and f.endswith(".yaml"))
        for f in files)


def macos_lane(files: list[str], *, red_fix: bool = False, root: Path = _REPO_ROOT) -> bool:
    """Whether a pull request or merge-queue diff runs the Rust tests on macOS: a path under
    ``_MACOS_PREFIXES`` or naming a ``_MACOS_NAME_TOKENS`` word, a test file that runs on macOS
    and not on Linux, the ``dev-red-fix`` label, or an empty diff."""
    files = [f.strip() for f in files if f.strip()]
    if red_fix or not files:
        return True
    if any(_macos_path(f) for f in files):
        return True
    exclusive = _macos_not_linux_tests(root)
    return any(f in exclusive for f in files)


def macos_python_lane(files: list[str], *, red_fix: bool = False, root: Path = _REPO_ROOT) -> bool:
    """Whether the diff runs the macOS-marked Python tests: :func:`macos_lane`'s rule over the
    Python-relevant paths alone, so the Rust core never starts them."""
    files = [f.strip() for f in files if f.strip()]
    if red_fix or not files:
        return True
    python = [f for f in files if not _py_irrelevant(f)]
    if any(_macos_path(f) for f in python):
        return True
    if not python:
        return False
    exclusive = _macos_not_linux_tests(root)
    return any(f in exclusive for f in python)


# A pull request head that changes one of these runs the full Linux suite: every test leans on
# them (#1279). So does a non-test file under tests/ (a conftest, fixture or helper).
_FULL_SUITE_PATHS = (".github/", "scripts/ci/", "scripts/run_tests", "pyproject.toml", "uv.lock",
                     "toolsets.py", "tools/registry.py")


def _is_test_file(path: str) -> bool:
    name = posixpath.basename(path)
    return name.startswith("test_") and name.endswith(".py")


def _full_suite(files: list[str]) -> bool:
    return any(f.startswith(_FULL_SUITE_PATHS) or (f.startswith("tests/") and not _is_test_file(f))
               for f in files)


def _module_paths(module: str) -> tuple[str, str]:
    base = module.replace(".", "/")
    return f"{base}.py", f"{base}/__init__.py"


def _imported_paths(text: str) -> set[str]:
    """Repo-relative paths an absolute import in *text* may load, wherever the import sits (test
    functions import lazily). ``from a import b`` may name a module ``a/b`` or a symbol of ``a``."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return set()
    paths: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                paths.update(_module_paths(alias.name))
        elif isinstance(node, ast.ImportFrom) and node.module and not node.level:
            paths.update(_module_paths(node.module))
            for alias in node.names:
                paths.update(_module_paths(f"{node.module}.{alias.name}"))
    return paths


@functools.cache
def _file_imports(path: Path) -> frozenset[str]:
    """:func:`_imported_paths` of the file, read once: the selection and the parity list both ask."""
    return frozenset(_imported_paths(path.read_text(encoding="utf-8-sig", errors="replace")))


def selected_tests(files: list[str], root: Path = _REPO_ROOT) -> list[str]:
    """The Linux test files a pull request head runs: the test files in the diff, the test files
    that import a changed module, and the test files in a changed file's mirrored folder under
    tests/ (``agent/x.py`` -> ``tests/agent/``). Drawn from the shards' own discovery."""
    spec = importlib.util.spec_from_file_location(
        "run_tests_parallel", root / "scripts" / "run_tests_parallel.py")
    if spec is None or spec.loader is None:
        raise ImportError("Failed to load run_tests_parallel.py")
    runner = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(runner)
    changed = {f.strip() for f in files if f.strip()}
    folders = {posixpath.dirname(f) if f.startswith("tests/") else
               posixpath.join("tests", posixpath.dirname(f)).rstrip("/") for f in changed}
    selected = []
    for path in runner._discover_files([root / "tests"]):
        rel = path.relative_to(root).as_posix()
        if rel in changed or posixpath.dirname(rel) in folders or changed & _file_imports(path):
            selected.append(rel)
    return selected


# The crates whose binaries the parity tests run, and the only places under tests/ that look for
# one: a test that needs a binary sits at one of these paths or imports it (#1763).
_PARITY_CRATES = ("crates/lina-turn-host/", "crates/lina-store-reader/", "crates/lina-cli/")
_PARITY_LOCATORS = (
    "tests/tui_gateway/_turn_host_parity_support.py",
    "tests/hermes_state/store_reader_parity/",
    "tests/hermes_cli/test_rust_cli_entry_parity.py",
    "tests/plugins/memory/lina/test_store_reader_pool.py",
    "tests/plugins/memory/lina/test_store_reader_transactions.py",
)


def parity_tests(root: Path = _REPO_ROOT) -> list[str]:
    """The test files the parity job runs: each sits at a :data:`_PARITY_LOCATORS` path or imports
    one, directly or through other files under tests/. Without a built binary these skip."""
    imports = {path.relative_to(root).as_posix(): _file_imports(path) for path in (root / "tests").rglob("*.py")}
    reached = {rel for rel in imports if rel.startswith(_PARITY_LOCATORS)}
    while more := {rel for rel, paths in imports.items() if rel not in reached and paths & reached}:
        reached |= more
    return sorted(rel for rel in reached if _is_test_file(rel))


def _event_payload() -> dict:
    """The Actions event payload, or ``{}`` when it is absent or unreadable."""
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    if not event_path:
        return {}
    try:
        with open(event_path, encoding="utf-8-sig") as fh:
            payload = json.load(fh)
    except (OSError, json.JSONDecodeError):
        return {}
    return payload if isinstance(payload, dict) else {}


def _pull_request_number() -> str | None:
    """Read the PR number from the Actions event payload, if present.

    A merge-queue ref names the pull request as ``gh-readonly-queue/<base>/pr-<n>-<sha>``.
    """
    payload = _event_payload()
    number = (payload.get("pull_request") or {}).get("number")
    if number:
        return str(number)
    if os.environ.get("EVENT_NAME") != "merge_group":
        return None
    name = str((payload.get("merge_group") or {}).get("head_ref") or "").rsplit("/", 1)[-1]
    if not name.startswith("pr-"):
        return None
    parsed, sep, sha = name[3:].partition("-")
    if sep and parsed.isdigit() and sha and all(c in "0123456789abcdef" for c in sha):
        return parsed
    return None


def _gh_lines(*args: str) -> list[str] | None:
    """Run ``gh`` and return its stdout lines, or ``None`` when it fails."""
    try:
        completed = subprocess.run(
            ["gh", *args],
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    return [line.strip() for line in completed.stdout.splitlines() if line.strip()]


def pull_request_changed_files() -> list[str]:
    """Recover the PR file list when the compare API returned nothing.

    ``detect-changes`` calls ``repos/.../compare/base...head`` with raw SHAs.
    A fork force-push can 404 for ~30s until GitHub attaches the new head SHA
    to the base repo, so the action fails open with an empty file list and
    runs every lane even when the change is narrow.

    The pull-request files endpoint already knows the PR's files (it is how
    this action used to classify), so use it as a fallback on pull_request
    events only. Push/dispatch keep the empty-diff fail-open.
    """
    if os.environ.get("EVENT_NAME") != "pull_request":
        return []
    repo = os.environ.get("REPO") or os.environ.get("GITHUB_REPOSITORY") or ""
    pr = _pull_request_number()
    if not repo or not pr:
        return []
    return _gh_lines("api", "--paginate", f"repos/{repo}/pulls/{pr}/files", "--jq", ".[].filename") or []


def pull_request_labels() -> list[str]:
    """The pull request's labels as they are now, not as the event saw them.

    A re-run replays the original event payload, so the payload alone would
    miss a ``dev-red-fix`` label added after the push. The API answer wins; the
    payload is the fallback when the API call fails. A merge-queue entry has
    no labels in its payload, so the same API call reads the pull request
    named by the queue ref.
    """
    if os.environ.get("EVENT_NAME") not in ("pull_request", "merge_group"):
        return []
    repo = os.environ.get("REPO") or os.environ.get("GITHUB_REPOSITORY") or ""
    pr = _pull_request_number()
    if repo and pr:
        live = _gh_lines("api", f"repos/{repo}/pulls/{pr}", "--jq", ".labels[].name")
        if live is not None:
            return live
    labels = (_event_payload().get("pull_request") or {}).get("labels") or []
    return [label["name"] for label in labels if isinstance(label, dict) and label.get("name")]


def main() -> int:
    if sys.argv[1:] == ["--parity-tests"]:
        print("\n".join(parity_tests()))
        return 0
    files = sys.stdin.read().splitlines()
    if sys.argv[1:] == ["--tests"]:
        # A Linux shard: the changed paths of head_diff in, the selected test files out.
        for test in selected_tests(files):
            print(test)
        return 0
    if not any(f.strip() for f in files):
        recovered = pull_request_changed_files()
        if recovered:
            print(
                f"compare API returned no files; recovered {len(recovered)} "
                "path(s) from the pull request files endpoint",
                file=sys.stderr,
            )
            files = recovered
    labels = pull_request_labels()
    lanes = classify(files)
    lanes["macos"] = macos_lane(files, red_fix=DEV_RED_FIX_LABEL in labels)
    lanes["macos_python"] = macos_python_lane(files, red_fix=DEV_RED_FIX_LABEL in labels)
    head_diff = [f.strip() for f in files if f.strip()]
    selected = selected_tests(head_diff) if head_diff else []
    if set(selected) & set(parity_tests()):
        lanes["parity"] = True
    if (os.environ.get("EVENT_NAME") != "pull_request" or DEV_RED_FIX_LABEL in labels
            or not head_diff or _full_suite(head_diff)):
        head_diff = []
    elif not selected:
        lanes["python"] = False
    out = "\n".join(f"{key}={str(value).lower()}" for key, value in lanes.items())
    out += "\nhead_diff<<HEAD_DIFF_END\n" + "".join(f"{f}\n" for f in head_diff) + "HEAD_DIFF_END"
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)  # echo for local runs + CI step logs
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
