"""Classify pull request and merge queue changes into CI work lanes."""

from __future__ import annotations

import json
import os
import subprocess
import sys

_BROWSER_SETUP = "scripts/ci/browser-apt.sh"
_BROWSER_PATHS = ("services/browser/", "tests/browser/")
_HELPER_PATHS = ("services/helper/", "contracts/masking/")
_APP_FILES = {"Cargo.toml", "contracts/models/efforts.json", "docs/design/tokens.json", _BROWSER_SETUP}
# The lens reads shared talk text and models. Its simulator uses SyntheticSource and the app fixtures.
_GLASSES_PATHS = ("apps/glasses/", "apps/client/src/api/", "apps/client/src/data/", "apps/client/src/model/", "apps/web/src/fixtures/", "apps/web/src/data/")
_GLASSES_FILES = {
    "apps/client/src/words.ts", "apps/web/src/screens/talk.tsx", "apps/web/src/push.ts", "apps/client/src/activity/lines.ts",
    "apps/client/src/views/access-model.ts", "apps/client/src/views/view-model.ts",
    "apps/glasses/vite.glasses.config.ts", "apps/glasses/vitest.glasses.config.ts", "apps/tsconfig.json",
    "apps/scripts/generate-client.mjs", "apps/scripts/version.ts", *_APP_FILES,
    "apps/package.json", "apps/package-lock.json",
}
_COMPARE_CAP, _PULL_FILES_CAP = 300, 3000
_FULL_PATHS = (
    ".github/workflows/", ".github/actions/", ".github/ci-stages.yml",
    ".github/release-milestones.json", "scripts/release/", "deploy/",
)
_FULL_TEXT = {
    "LICENSES/release-notices.txt",
    "services/helper/macos/app/Sources/HelperCore/excluded-apps.txt",
}
_PROSE = (".md", ".mdx", ".rst", ".txt")
_CI_SCRIPT_PATHS = (
    "tests/ci/", "tests/design-eval/", "scripts/ci/", ".github/", "deploy/server/install.sh", "scripts/release/",
    "scripts/dev/", "scripts/trunk.py",
)
_MODULE_READMES = {
    "apps/README.md", "apps/native/README.md",
    "services/helper/macos/README.md", "services/helper/macos/unlock/README.md",
}
RED_FIX_LABELS = frozenset({"dev-red-fix", "main-red-fix"})
_PR_OS_TOKENS = (
    "macos", "darwin", "launchd", "keychain", "windows", "win32", "linux",
    "android", "/ios/", "arm64", "aarch64", "landlock", "seccomp",
)


def classify(files: list[str]) -> dict[str, bool]:
    files = [f.strip() for f in files if f.strip()]
    every = not files or any(f.startswith((".github/workflows/ci.yml", ".github/actions/")) and not f.lower().endswith(_PROSE) for f in files)
    schema = any(f.startswith("contracts/openapi/") and f.endswith(".yaml") for f in files)
    # The service tests import browser task fixtures and the task suite drives the service.
    browser = every or any(f.startswith(_BROWSER_PATHS) or f == _BROWSER_SETUP for f in files)
    return {
        "helper": every or any(f.startswith(_HELPER_PATHS) and f not in _MODULE_READMES for f in files),
        "ci_scripts": every or any(f.startswith(_CI_SCRIPT_PATHS) for f in files),
        "app": every or schema or any((f.startswith("apps/") and f not in _MODULE_READMES) or f in _APP_FILES for f in files),
        "glasses": every or schema or any(f.startswith(_GLASSES_PATHS) or f in _GLASSES_FILES for f in files),
        "browser": browser,
        "browser_service": browser,
    }


def _full_path(path: str, *, pr: bool) -> bool:
    if path.lower().endswith(_PROSE):
        return path in _FULL_TEXT
    if path.startswith("scripts/ci/"):
        # A standalone check runs in its own lane. Keep unknown CI infrastructure on the full path.
        if path == "scripts/ci/check_old_names.py":
            return True
        return not (path.startswith(("scripts/ci/check_", "scripts/ci/domain_")) and path.endswith((".py", ".sh")))
    if path.rsplit("/", 1)[-1] == "rust-toolchain.toml" or path.endswith((".config/nextest.toml", ".cargo/config.toml")):
        return True
    if path.startswith(_FULL_PATHS):
        return True
    # Platform-specific PRs run every suite before merge. Queue entries follow the affected package.
    if not pr or not path.startswith(("apps/", "services/")):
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
    full = not files or event not in ("pull_request", "merge_group") or red_fix or any(
        _full_path(f.strip(), pr=event == "pull_request") for f in files
    )
    lanes = classify([] if full else files)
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
