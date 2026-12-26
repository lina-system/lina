"""Classify a PR's changed files into CI work lanes."""

from __future__ import annotations

import json
import os
import subprocess
import sys

_APP, _ENGINE, _BROWSER = "apps/", "agent-runtime/", "tests/browser/"
_BROWSER_SETUP = "scripts/ci/browser-apt.sh"
# Plain Node scripts that no Rust or engine test reads. The library job runs their tests.
_DESIGN_EVAL = "tests/design-eval/"
# The lens reads shared talk text and models. Its simulator uses SyntheticSource and the app fixtures.
_GLASSES_PATHS = ("apps/glasses/", "apps/client/src/api/", "apps/client/src/data/", "apps/client/src/model/", "apps/web/src/fixtures/", "apps/web/src/data/")
_GLASSES_FILES = {
    "apps/client/src/words.ts", "apps/web/src/screens/talk.tsx", "apps/web/src/push.ts", "apps/client/src/activity/lines.ts",
    "apps/client/src/views/access-model.ts", "apps/client/src/views/view-model.ts",
    "apps/glasses/vite.glasses.config.ts", "apps/glasses/vitest.glasses.config.ts", "apps/tsconfig.json",
    "apps/scripts/generate-client.mjs", "apps/scripts/version.ts", "Cargo.toml",
    "apps/package.json", "apps/package-lock.json", _BROWSER_SETUP,
}
_COMPARE_CAP, _PULL_FILES_CAP = 300, 3000
_WIDE_PATHS = (".github/workflows/ci.yml", ".github/actions/")
_FULL_PR_PATHS = (
    "storage/postgres/migrations/", "storage/postgres/renames.tsv",
    ".github/workflows/", ".github/actions/", ".github/ci-stages.yml",
    ".github/release-milestones.json", "scripts/release/", "deploy/",
)
_FULL_PR_TEXT = {
    "LICENSES/release-notices.txt",
    "services/helper/macos/app/Sources/HelperCore/excluded-apps.txt",
}
_CI_SCRIPT_PATHS = (
    "tests/ci/", "scripts/ci/", ".github/", "deploy/server/install.sh", "core/tests/", "core/Cargo.toml",
    "toolbox/skills/", "scripts/dev/skill_reach.py", "scripts/dev/skill_reach_cases.json",
    "storage/Cargo.toml", "cognition-engine/Cargo.toml", "services/node/Cargo.toml", "services/telegram/Cargo.toml",
)
# Standalone gate/maintenance scripts that core and engine tests never run.
_CI_ONLY_SCRIPTS = frozenset({
    "scripts/ci/auto_revert.py",
    "scripts/ci/cancel_dequeued.py",
    "scripts/ci/codex_review_gate.py",
    "scripts/ci/flaky_checks.py",
    "scripts/ci/nightly_issue.py",
    "scripts/ci/queue_tested.py",
    "scripts/ci/queue_trend.py",
})
_MODULE_READMES = frozenset({
    "agent-runtime/README.md",
    "agents/README.md",
    "apps/README.md",
    "apps/native/README.md",
    "cognition-engine/README.md",
    "contracts/README.md",
    "core/README.md",
    "toolbox/README.md",
    "services/README.md",
    "services/helper/macos/README.md",
    "services/helper/macos/unlock/README.md",
    "storage/README.md",
    "storage/postgres/migrations/README.md",
})
# The talk routes of the core and what the real-core browser test starts them with (apps/web/tests/core-talk.spec.ts).
_TALK_PATHS = ("core/src/talk", "core/src/adapters/serve/talk", "tests/mock-gateway/", "scripts/mock-core.sh")
_ENGINE_PATHS = (_ENGINE, "tests/mock-gateway/", *_WIDE_PATHS)
_ENGINE_RS_FILENAMES = frozenset({
    "Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain", "rust-toolchain.toml",
    "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml",
})
_ENGINE_RS_PATHS = (
    f"{_ENGINE}crates/", f"{_ENGINE}.cargo/", f"{_ENGINE}.config/nextest.toml",
    f"{_ENGINE}scripts/run-rs-task.ts", f"{_ENGINE}package.json", *_WIDE_PATHS,
)
# The helper's Swift tests read the shared masking inputs.
_HELPER_PATHS = ("services/helper/", "contracts/masking/")
_LIBRARY_PATHS = ("toolbox/", _DESIGN_EVAL, "scripts/ci/check_library_tests.py", *_WIDE_PATHS)
_CORE_DOCS = frozenset({"docs/core/engine.md"})
RED_FIX_LABELS = frozenset({"dev-red-fix", "main-red-fix"})
_PLATFORM_PREFIXES = (
    *_WIDE_PATHS, "services/helper/", "rust-toolchain.toml", ".cargo/", "Cargo.toml", "Cargo.lock",
    "core/Cargo.toml", "core/build.rs", "storage/Cargo.toml", "cognition-engine/Cargo.toml",
    "services/node/Cargo.toml", "services/telegram/Cargo.toml", "scripts/release/pack_server.sh",
    # Native add-on inputs and the worker package are shared by the platform builds.
    "agent-runtime/Cargo.toml", "agent-runtime/Cargo.lock", "agent-runtime/rust-toolchain.toml", "agent-runtime/.cargo/",
    "agent-runtime/crates/", "agent-runtime/packages/natives/", "agent-runtime/scripts/bazel-natives.ts",
    "agent-runtime/bun.lock", "agent-runtime/package.json", "agent-runtime/lina/build.ts", "agent-runtime/lina/test/worker-package.test.ts",
    "agent-runtime/packages/coding-agent/scripts/build-binary.ts",
    # Only the macOS jobs write and read a test archive.
    ".config/", "scripts/ci/cargo_test_parallel.py",
)
_MACOS_NAME_TOKENS = ("macos", "darwin", "launchd", "keychain")
_PR_OS_TOKENS = (*_MACOS_NAME_TOKENS, "windows", "win32", "linux", "android", "/ios/", "arm64", "aarch64", "landlock", "seccomp")
_RUST_PLATFORM_TOKENS = ("locale", "linux", "arm64", "aarch64", "platform")
# The node, goals and placement code whose tests start real nodes and read the machine's own capacity, which differs on
# macOS: #1843 passed on Linux and turned the trunk's macOS run red only after it merged (lina#1947).
_PLATFORM_CORE_PATHS = (
    "services/node/",
    "services/telegram/",
    "core/src/goals",
    "core/src/adapters/serve/node",
    "core/src/platform/nodes",
    "core/tests/node_suite",
    "core/tests/goals_suite",
    "core/tests/goal_suite",
    "core/tests/lina_node/",
    "core/src/adapters/serve/goal_",
    "core/src/adapters/tools/goal_",
    "core/src/adapters/wire/landlock.rs",
    "core/src/adapters/wire/worker.rs",
    "core/tests/worker_",
    "core/src/platform/models/judge/check.rs",
    "core/src/platform/models/judge/tests.rs",
    "core/src/platform/scheduler/script",
    "core/tests/engine_local/goal.rs",
    "core/tests/engine_local/precheck.rs",
    # Keep the other inputs from skipped entries narrow, especially under tests/talk/ (#2071).
    "core/src/memory/pages/history.rs",
    "core/src/memory/reembed.rs",
    "core/src/platform/models/model/parts.rs",
    "core/src/adapters/serve/oauth.rs",
    "core/src/adapters/tools/skill_view.rs",
    "core/tests/engine_local/reembed.rs",
    "core/tests/talk/secrets",
)


def _is_plain_doc(path: str) -> bool:
    """Markdown or changelog text that Rust and engine tests never read."""
    if path in _CORE_DOCS or (path.startswith("contracts/openapi/") and path.endswith(".yaml")):
        return False
    if path in _MODULE_READMES or path.startswith("changelog.d/"):
        return True
    if not path.endswith(".md"):
        return False
    return "/" not in path or path.startswith(("docs/", ".agents/"))


def _is_ci_only(path: str) -> bool:
    """Lint checks, merge-gate scripts, and CI unit tests that core and engine tests never run."""
    if path.startswith("tests/ci/") or path in _CI_ONLY_SCRIPTS:
        return True
    if path in ("scripts/ci/check_library_tests.py", "scripts/ci/check_rust_fmt.py"):
        return False
    return path.startswith("scripts/ci/check_") and path.endswith((".py", ".sh"))


def _is_engine_rs(path: str) -> bool:
    if path.startswith(_ENGINE_RS_PATHS):
        return True
    if not path.startswith(_ENGINE):
        return False
    return path.endswith(".rs") or path.rsplit("/", 1)[-1] in _ENGINE_RS_FILENAMES


def _is_non_wide_github(path: str) -> bool:
    return path.startswith(".github/") and not path.startswith(_WIDE_PATHS)


def classify(files: list[str]) -> dict[str, bool]:
    files = [f.strip() for f in files if f.strip()]
    every = not files
    wide = every or any(f.startswith(_WIDE_PATHS) for f in files)
    schema = any(f.startswith("contracts/openapi/") and f.endswith(".yaml") for f in files)
    # The App job installs the versions of the tests' image and fails when they differ (.github/actions/runner-postgres).
    app = every or schema or "core/tests/support/postgres-image" in files or any(f.startswith((_APP, *_WIDE_PATHS)) and not _is_plain_doc(f) for f in files)
    return {
        "helper": wide or any(f.startswith(_HELPER_PATHS) and not _is_plain_doc(f) for f in files),
        "macos": wide,
        "arm64": wide,
        "ci_scripts": every or any(f.startswith(_CI_SCRIPT_PATHS) for f in files),
        "core": every or any(
            not f.startswith((_APP, _ENGINE, _BROWSER, _DESIGN_EVAL))
            and not _is_plain_doc(f)
            and not _is_non_wide_github(f)
            and not _is_ci_only(f)
            for f in files
        ),
        "app": app,
        "glasses": every or schema or any((f.startswith(_GLASSES_PATHS) or f in _GLASSES_FILES) and not _is_plain_doc(f) for f in files),
        "talk": app or any(f.startswith(_TALK_PATHS) for f in files),
        "contract": every or any(
            not f.startswith((_APP, _BROWSER, _DESIGN_EVAL))
            and not _is_plain_doc(f)
            and not _is_non_wide_github(f)
            and not _is_ci_only(f)
            for f in files
        ),
        "engine": every or any(f.startswith(_ENGINE_PATHS) and not _is_plain_doc(f) for f in files),
        "engine_rs": every or any(_is_engine_rs(f) and not _is_plain_doc(f) for f in files),
        "library": every or any(f.startswith(_LIBRARY_PATHS) and not _is_plain_doc(f) for f in files),
        # The browser task suite is a Node package of its own that no Rust or engine test reads.
        "browser": every or any(f.startswith(_BROWSER) or f == _BROWSER_SETUP for f in files),
    }

def _platform_path(path: str) -> bool:
    if _is_plain_doc(path):
        return False
    if path.startswith((*_PLATFORM_PREFIXES, *_PLATFORM_CORE_PATHS)):
        return True
    if path.startswith("agent-runtime/packages/"):
        return path.endswith("/package.json") or ("/src/" in path and "worker" in path.rsplit("/", 1)[-1])
    if path.startswith((_APP, _ENGINE, _BROWSER, _DESIGN_EVAL)):
        return False
    name = path.lower()
    return any(t in name for t in _MACOS_NAME_TOKENS) or (
        path.startswith(("core/", "storage/", "cognition-engine/", "services/")) and any(t in name for t in _RUST_PLATFORM_TOKENS)
    )


def platform_lane(files: list[str], *, red_fix: bool = False) -> bool:
    files = [f.strip() for f in files if f.strip()]
    return red_fix or not files or any(_platform_path(f) for f in files)


def _full_pr_path(path: str) -> bool:
    if path.lower().endswith((".md", ".mdx", ".rst", ".txt")):
        return path in _FULL_PR_TEXT
    if path.startswith("scripts/ci/"):
        # A standalone check runs in its own lane. Keep unknown CI infrastructure on the full path.
        if path == "scripts/ci/check_old_names.py":
            return True  # Both core and runtime prompt tests import its rules.
        return not (path.startswith(("scripts/ci/check_", "scripts/ci/domain_")) and path.endswith((".py", ".sh")))
    if path.rsplit("/", 1)[-1] == "rust-toolchain.toml" or path.endswith((".config/nextest.toml", ".cargo/config.toml")):
        return True
    if path.startswith(_FULL_PR_PATHS):
        return True
    # The queue's Rust platform filter excludes apps and most runtime packages.
    if not path.startswith((_APP, _ENGINE, "core/", "storage/", "cognition-engine/", "services/")):
        return False
    name = path.lower()
    return name.endswith((".swift", ".plist", ".entitlements", ".ps1")) or any(t in name for t in _PR_OS_TOKENS)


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
    return (_gh_lines("api", "--paginate", f"repos/{repo}/pulls/{pr}/files", "--jq",
                      ".[] | .filename, (.previous_filename // empty)") or []) if repo and pr else []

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
        files = recovered if len(recovered) < _PULL_FILES_CAP else []
    red_fix = not RED_FIX_LABELS.isdisjoint(pull_request_labels())
    event = os.environ.get("EVENT_NAME")
    full = not files or event in ("push", "workflow_dispatch", "schedule") or (
        event == "pull_request" and (red_fix or any(_full_pr_path(f.strip()) for f in files))
    )
    # An empty diff already selects every area. Queue entries keep their own path filters.
    lanes = classify([] if full else files)
    lanes["macos"] = lanes["arm64"] = full or (event != "pull_request" and platform_lane(files, red_fix=red_fix))
    lanes["full"] = full
    lanes["dev_red_fix"] = red_fix
    out = "\n".join(f"{key}={str(value).lower()}" for key, value in lanes.items())
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
