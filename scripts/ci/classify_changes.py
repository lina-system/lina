"""Classify a PR's changed files into CI work lanes."""

from __future__ import annotations

import json
import os
import subprocess
import sys

_APP, _ENGINE, _BROWSER = "app/", "agent-runtime/", "tests/browser/"
_BROWSER_SETUP = "scripts/ci/browser-apt.sh"
# The lens reads shared talk text and models. Its simulator uses SyntheticSource and the app fixtures.
_GLASSES_PATHS = ("app/src/glasses/", "app/src/api/", "app/src/data/", "app/src/model/", "app/src/fixtures/")
_GLASSES_FILES = {
    "app/src/words.ts", "app/src/screens/talk.tsx", "app/src/push.ts", "app/src/activity/lines.ts",
    "app/src/views/access-model.ts", "app/src/views/view-model.ts",
    "app/vite.glasses.config.ts", "app/vitest.glasses.config.ts", "app/tsconfig.json",
    "app/scripts/generate-client.mjs", "app/scripts/version.ts", "Cargo.toml",
    "app/package.json", "app/package-lock.json", _BROWSER_SETUP,
}
_COMPARE_CAP, _PULL_FILES_CAP = 300, 3000
_WIDE_PATHS = (".github/workflows/ci.yml", ".github/actions/")
_CI_SCRIPT_PATHS = ("tests/ci/", "scripts/ci/", ".github/", "crates/lina-core/tests/", "crates/lina-core/Cargo.toml")
# The talk routes of the core and what the real-core browser test starts them with (app/tests/core-talk.spec.ts).
_TALK_PATHS = ("crates/lina-core/src/talk", "crates/lina-core/src/serve/talk", "tests/mock-gateway/", "scripts/mock-core.sh")
_ENGINE_PATHS = (_ENGINE, "tests/mock-gateway/", *_WIDE_PATHS)
_LIBRARY_PATHS = ("library/", "scripts/ci/check_library_tests.py", *_WIDE_PATHS)
_CORE_DOCS = frozenset({"docs/core/engine.md"})
RED_FIX_LABELS = frozenset({"dev-red-fix", "main-red-fix"})
_PLATFORM_PREFIXES = (
    *_WIDE_PATHS, "services/helper/", "rust-toolchain.toml", ".cargo/", "Cargo.toml", "Cargo.lock",
    "crates/lina-core/Cargo.toml", "crates/lina-core/build.rs", "scripts/release/pack_server.sh",
    # Native add-on inputs and the worker package are shared by the platform builds.
    "agent-runtime/Cargo.toml", "agent-runtime/Cargo.lock", "agent-runtime/rust-toolchain.toml", "agent-runtime/.cargo/",
    "agent-runtime/crates/", "agent-runtime/packages/natives/", "agent-runtime/scripts/bazel-natives.ts",
    "agent-runtime/bun.lock", "agent-runtime/package.json", "agent-runtime/lina/build.ts", "agent-runtime/lina/test/worker-package.test.ts",
    "agent-runtime/packages/coding-agent/scripts/build-binary.ts",
)
_MACOS_NAME_TOKENS = ("macos", "darwin", "launchd", "keychain")
_RUST_PLATFORM_TOKENS = ("locale", "linux", "arm64", "aarch64", "platform")
# The node, goals and placement code whose tests start real nodes and read the machine's own capacity, which differs on
# macOS: #1843 passed on Linux and turned the trunk's macOS run red only after it merged (lina#1947).
_PLATFORM_CORE_PATHS = (
    "crates/lina-core/src/bin/lina-node/",
    "crates/lina-core/src/goals",
    "crates/lina-core/src/serve/node",
    "crates/lina-core/src/nodes",
    "crates/lina-core/tests/node_suite",
    "crates/lina-core/tests/goals_suite",
    "crates/lina-core/tests/goal_suite",
    "crates/lina-core/tests/lina_node/",
    "crates/lina-core/src/serve/goal_",
    "crates/lina-core/src/tools/goal_",
    "crates/lina-core/src/wire/landlock.rs",
    "crates/lina-core/src/wire/worker.rs",
    "crates/lina-core/tests/worker_",
    "crates/lina-core/src/judge/check.rs",
    "crates/lina-core/src/judge/tests.rs",
    "crates/lina-core/src/scheduler/script",
    "crates/lina-core/tests/engine_local/goal.rs",
    "crates/lina-core/tests/engine_local/precheck.rs",
    # Keep the other inputs from skipped entries narrow, especially under tests/talk/ (#2071).
    "crates/lina-core/src/memory/pages/history.rs",
    "crates/lina-core/src/memory/reembed.rs",
    "crates/lina-core/src/model/parts.rs",
    "crates/lina-core/src/serve/oauth.rs",
    "crates/lina-core/src/tools/skill_view.rs",
    "crates/lina-core/tests/engine_local/reembed.rs",
    "crates/lina-core/tests/talk/secrets",
)


def _is_plain_doc(path: str) -> bool:
    """Markdown or changelog text that Rust and engine tests never read."""
    if path in _CORE_DOCS or (path.startswith("contracts/openapi/") and path.endswith(".yaml")):
        return False
    if path.startswith("changelog.d/"):
        return True
    if not path.endswith(".md"):
        return False
    return "/" not in path or path.startswith(("docs/", ".agents/"))


def _is_non_wide_github(path: str) -> bool:
    return path.startswith(".github/") and not path.startswith(_WIDE_PATHS)


def classify(files: list[str]) -> dict[str, bool]:
    files = [f.strip() for f in files if f.strip()]
    every = not files
    wide = every or any(f.startswith(_WIDE_PATHS) for f in files)
    schema = any(f.startswith("contracts/openapi/") and f.endswith(".yaml") for f in files)
    app = every or schema or any(f.startswith((_APP, *_WIDE_PATHS)) for f in files)
    return {
        "helper": wide or any(f.startswith("services/helper/") for f in files),
        "macos": wide,
        "arm64": wide,
        "ci_scripts": every or any(f.startswith(_CI_SCRIPT_PATHS) for f in files),
        "core": every or any(
            not f.startswith((_APP, _ENGINE, _BROWSER)) and not _is_plain_doc(f) and not _is_non_wide_github(f)
            for f in files
        ),
        "app": app,
        "glasses": every or schema or any(f.startswith(_GLASSES_PATHS) or f in _GLASSES_FILES for f in files),
        "talk": app or any(f.startswith(_TALK_PATHS) for f in files),
        "contract": every or any(
            not f.startswith((_APP, _BROWSER)) and not _is_plain_doc(f) and not _is_non_wide_github(f)
            for f in files
        ),
        "engine": every or any(f.startswith(_ENGINE_PATHS) for f in files),
        "library": every or any(f.startswith(_LIBRARY_PATHS) for f in files),
        # The browser task suite is a Node package of its own that no Rust or engine test reads.
        "browser": every or any(f.startswith(_BROWSER) or f == _BROWSER_SETUP for f in files),
    }

def _platform_path(path: str) -> bool:
    if path.startswith((*_PLATFORM_PREFIXES, *_PLATFORM_CORE_PATHS)):
        return True
    if path.startswith("agent-runtime/packages/"):
        return path.endswith("/package.json") or ("/src/" in path and "worker" in path.rsplit("/", 1)[-1])
    if path.startswith((_APP, _ENGINE, _BROWSER)):
        return False
    name = path.lower()
    return any(t in name for t in _MACOS_NAME_TOKENS) or (
        path.startswith("crates/") and any(t in name for t in _RUST_PLATFORM_TOKENS)
    )


def platform_lane(files: list[str], *, red_fix: bool = False) -> bool:
    files = [f.strip() for f in files if f.strip()]
    return red_fix or not files or any(_platform_path(f) for f in files)

def _event_payload() -> dict:
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    if not event_path:
        return {}
    try:
        with open(event_path, encoding="utf-8-sig") as fh:
            payload = json.load(fh)
    except (OSError, json.JSONDecodeError):
        return {}
    return payload if isinstance(payload, dict) else {}

def _pr_context() -> tuple[str, str | None]:
    payload = _event_payload()
    if number := (payload.get("pull_request") or {}).get("number"):
        pr = str(number)
    elif os.environ.get("EVENT_NAME") == "merge_group":
        name = str((payload.get("merge_group") or {}).get("head_ref") or "").rsplit("/", 1)[-1]
        parsed, sep, sha = name[3:].partition("-") if name.startswith("pr-") else ("", "", "")
        pr = parsed if sep and parsed.isdigit() and sha and all(c in "0123456789abcdef" for c in sha) else None
    else:
        pr = None
    return (os.environ.get("REPO") or os.environ.get("GITHUB_REPOSITORY") or ""), pr

def _gh_lines(*args: str) -> list[str] | None:
    try:
        completed = subprocess.run(["gh", *args], check=False, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    return [line.strip() for line in completed.stdout.splitlines() if line.strip()]

def pull_request_changed_files() -> list[str]:
    """Fallback when compare API 404s on a fork force-push or hits its 300-file cap."""
    if os.environ.get("EVENT_NAME") != "pull_request":
        return []
    repo, pr = _pr_context()
    return (_gh_lines("api", "--paginate", f"repos/{repo}/pulls/{pr}/files", "--jq", ".[].filename") or []) if repo and pr else []

def pull_request_labels() -> list[str]:
    if os.environ.get("EVENT_NAME") not in ("pull_request", "merge_group"):
        return []
    repo, pr = _pr_context()
    if repo and pr and (live := _gh_lines("api", f"repos/{repo}/pulls/{pr}", "--jq", ".labels[].name")) is not None:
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
    elif not files and (recovered := pull_request_changed_files()):
        print(f"compare API returned no files; recovered {len(recovered)} path(s) from the pull request files endpoint", file=sys.stderr)
        files = recovered
    red_fix = not RED_FIX_LABELS.isdisjoint(pull_request_labels())
    lanes = classify(files)
    lanes["macos"] = lanes["arm64"] = platform_lane(files, red_fix=red_fix)
    lanes["dev_red_fix"] = red_fix
    out = "\n".join(f"{key}={str(value).lower()}" for key, value in lanes.items())
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
