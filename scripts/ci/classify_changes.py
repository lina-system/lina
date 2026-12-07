"""Classify a PR's changed files into CI work lanes.

Reads newline-separated changed paths on stdin and writes ``key=value`` booleans (one per lane)
to ``$GITHUB_OUTPUT`` and stdout, for the ``detect-changes`` composite action. A pull request and
a merge-queue entry both follow their diff. An empty diff fails open: every lane is on.

Lanes:

* ``scan``       - supply-chain scan (Python files, ``.pth``, setup hooks).
* ``helper``     - the LINA Helper macOS job (``helper/``).
* ``macos``      - the Rust tests on macOS (:func:`macos_lane`).
* ``ci_scripts`` - CI's own script tests (``tests/ci/``).
* ``core``       - the Rust tests on Linux (:func:`core_lane`): any path outside ``app/`` and
  ``engine/``.
* ``app``        - the app's jobs (:func:`app_lane`): ``app/``, or a schema file under ``docs/api/`` its
  types are generated from.
* ``contract``   - the Engine contract job (:func:`contract_lane`): the real core pump against the
  real engine, so a change to either side or to what builds them.

A ``.github/`` change also turns ``scan``, ``helper``, ``ci_scripts``, ``app`` and ``contract`` on.

``engine/`` (the vendored agent engine) starts none of these but ``contract``: its own workflow,
``engine.yml``, builds and tests it on its paths alone (docs/core/engine.md).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys

# The app (TypeScript, with its own Rust workspace in app/native): its jobs alone build and test it.
_APP = "app/"
# The engine (TypeScript and Rust, its own workspaces): engine.yml alone builds and tests it.
_ENGINE = "engine/"

# What the Engine contract job builds or runs: both sides of the wire, the scripted model, and the
# files that decide how they build.
_CONTRACT_PREFIXES = (
    _ENGINE,
    "crates/lina-core/src/wire/",
    "crates/lina-mock-magpie/",
    ".github/",
)
_CONTRACT_FILES = {
    "crates/lina-core/Cargo.toml",
    "crates/lina-core/src/wire.rs",
    "crates/lina-core/tests/engine_contract.rs",
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
}

# The compare API lists at most 300 files and the pull request files endpoint at most 3,000. A list
# that long may be cut, and a cut list could hide the one path that needs a lane.
_COMPARE_CAP = 300
_PULL_FILES_CAP = 3000

# Supply-chain scan: files that can execute code at install/import time.
_HELPER_PATHS = ("helper/",)
_SCAN_EXTS = (".py", ".pth")
_SCAN_FILES = {"setup.cfg"}

# What tests/ci/ asserts about.
_CI_SCRIPT_PATHS = ("tests/ci/", "scripts/ci/", "scripts/engine-upstream-pr.sh", ".github/")

# A pull request with this label runs the macOS tests, whatever it touches: a fix for a red dev
# must prove itself on macOS before it merges, not after (#86).
DEV_RED_FIX_LABEL = "dev-red-fix"

# Of .github/, only what the macOS job reads: its workflow and the actions it uses.
_MACOS_PREFIXES = ("helper/", "crates/lina-turn-host/", ".github/workflows/ci.yml", ".github/actions/",
                   "rust-toolchain.toml")
_MACOS_NAME_TOKENS = ("macos", "darwin", "launchd", "keychain")


def _is_scan(p: str) -> bool:
    return not p.startswith(_ENGINE) and (p.endswith(_SCAN_EXTS) or p in _SCAN_FILES)


def classify(files: list[str]) -> dict[str, bool]:
    """Map changed paths to ``{lane: should_run}``."""
    files = [f.strip() for f in files if f.strip()]
    every = not files
    wide = every or any(f.startswith(".github/") for f in files)
    return {
        "scan": wide or any(_is_scan(f) for f in files),
        # LINA: helper/macos (LINA Helper) runs its Swift and native checks on macOS.
        "helper": wide or any(f.startswith(_HELPER_PATHS) for f in files),
        # main() replaces this with macos_lane(), which also reads the label.
        "macos": wide,
        "ci_scripts": every or any(f.startswith(_CI_SCRIPT_PATHS) for f in files),
        "core": core_lane(files),
        "app": app_lane(files),
        "contract": contract_lane(files),
    }


def _macos_path(path: str) -> bool:
    if path.startswith((_APP, _ENGINE)):
        return False
    if path.startswith(_MACOS_PREFIXES):
        return True
    lowered = path.lower()
    return any(token in lowered for token in _MACOS_NAME_TOKENS)


def core_lane(files: list[str]) -> bool:
    """Whether the diff runs the Rust tests on Linux: a path outside ``app/`` and ``engine/``, or an
    empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return not files or any(not f.startswith((_APP, _ENGINE)) for f in files)


def app_lane(files: list[str]) -> bool:
    """Whether the diff runs the app's jobs: a path under ``app/``, a schema file under ``docs/api/``
    (the app's committed types are generated from them), a ``.github/`` file, or an empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return not files or any(
        f.startswith((_APP, ".github/")) or (f.startswith("docs/api/") and f.endswith(".yaml"))
        for f in files)


def contract_lane(files: list[str]) -> bool:
    """Whether the diff runs the Engine contract job: a path under ``_CONTRACT_PREFIXES`` or one of
    ``_CONTRACT_FILES``, or an empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return not files or any(f.startswith(_CONTRACT_PREFIXES) or f in _CONTRACT_FILES for f in files)


def macos_lane(files: list[str], *, red_fix: bool = False) -> bool:
    """Whether a pull request or merge-queue diff runs the Rust tests on macOS: a path under
    ``_MACOS_PREFIXES`` or naming a ``_MACOS_NAME_TOKENS`` word, the ``dev-red-fix`` label, or an
    empty diff."""
    files = [f.strip() for f in files if f.strip()]
    return red_fix or not files or any(_macos_path(f) for f in files)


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
    files = [f for f in sys.stdin.read().splitlines() if f.strip()]
    if len(files) >= _COMPARE_CAP:
        recovered = pull_request_changed_files()
        files = recovered if len(files) <= len(recovered) < _PULL_FILES_CAP else []
        print(f"compare API listed its cap of {_COMPARE_CAP} files; "
              f"{'classifying the ' + str(len(files)) + ' pull request files' if files else 'failing open'}",
              file=sys.stderr)
    elif not files:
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
    out = "\n".join(f"{key}={str(value).lower()}" for key, value in lanes.items())
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)  # echo for local runs + CI step logs
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
