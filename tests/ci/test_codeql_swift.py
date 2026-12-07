from __future__ import annotations

import re
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "codeql-swift.yml"
_SWIFT = "helper/macos/app/Sources/HelperApp/main.swift"


def _workflow() -> dict:
    return YAML(typ="safe").load(_WORKFLOW.read_text(encoding="utf-8"))


def _glob(pattern: str, value: str) -> bool:
    """GitHub's filter patterns: ``*`` stays within a segment, ``**`` crosses them."""
    regex = "".join(
        ".*" if part == "**" else "[^/]*" if part == "*" else re.escape(part)
        for part in re.split(r"(\*\*|\*)", pattern)
    )
    return re.fullmatch(regex, value) is not None


def _starts(event: str, target_branch: str = "", changed: tuple[str, ...] = ()) -> bool:
    triggers = _workflow()["on"]
    if event not in triggers:
        return False
    if event == "schedule":
        return True
    filters = triggers[event] or {}
    if "branches" in filters and not any(_glob(p, target_branch) for p in filters["branches"]):
        return False
    return "paths" not in filters or any(_glob(p, f) for p in filters["paths"] for f in changed)


def _step(action: str) -> dict:
    (step,) = [s for s in _workflow()["jobs"]["analyze"]["steps"] if s.get("uses", "").startswith(action + "@")]
    return step


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", (_SWIFT,)),
    ("pull_request", "main", (_SWIFT,)),
    ("pull_request", "dev", ("README.md", _SWIFT)),
    ("push", "dev", (_SWIFT,)),
    ("schedule", "", ()),
])
def test_a_run_starts_with_the_one_macos_job(event, branch, changed):
    assert _starts(event, branch, changed)
    jobs = _workflow()["jobs"].values()
    assert [(job["name"], job["runs-on"]) for job in jobs] == [("Analyze (swift)", "macos-latest")]


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", ("README.md",)),
    ("pull_request", "dev", (".github/workflows/codeql-swift.yml",)),
    ("pull_request", "release", (_SWIFT,)),
    ("push", "dev", ("README.md",)),
    ("push", "main", (_SWIFT,)),
    ("merge_group", "dev", (_SWIFT,)),
    ("workflow_dispatch", "dev", ()),
])
def test_no_run_starts(event, branch, changed):
    assert not _starts(event, branch, changed)


def test_codeql_traces_the_helpers_own_swift_build():
    steps = _workflow()["jobs"]["analyze"]["steps"]
    init = _step("github/codeql-action/init")
    analyze = _step("github/codeql-action/analyze")
    assert init["with"] == {"languages": "swift", "build-mode": "manual"}
    traced = steps[steps.index(init) + 1:steps.index(analyze)]
    commands = [line.strip() for step in traced for line in step.get("run", "").splitlines()]
    assert commands == ["make -C helper/macos swift-test", "make -C helper/macos app"]
    assert analyze["with"]["category"] == "/language:swift"


def test_every_action_is_pinned_to_a_commit():
    for action in ("actions/checkout", "github/codeql-action/init", "github/codeql-action/analyze"):
        assert re.fullmatch(r"[0-9a-f]{40}", _step(action)["uses"].split("@")[1])
