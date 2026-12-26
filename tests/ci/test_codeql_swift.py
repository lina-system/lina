from __future__ import annotations

import re
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "codeql-swift.yml"
_SWIFT = "services/helper/macos/app/Sources/HelperApp/main.swift"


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
    if "paths" not in filters:
        return True
    for file in changed:
        selected = False
        for pattern in filters["paths"]:
            if _glob(pattern.removeprefix("!"), file):
                selected = not pattern.startswith("!")
        if selected:
            return True
    return False


def _step(action: str) -> dict:
    (step,) = [s for s in _workflow()["jobs"]["analyze"]["steps"] if s.get("uses", "").startswith(action + "@")]
    return step


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", (_SWIFT,)),
    ("pull_request", "main", (_SWIFT,)),
    ("pull_request", "dev", ("README.md", _SWIFT)),
    ("pull_request", "main", ("services/helper/macos/AGENTS.md", _SWIFT)),
    ("push", "dev", (_SWIFT,)),
    ("push", "main", (_SWIFT,)),
    ("schedule", "", ()),
])
def test_a_run_starts_with_the_one_macos_job(event, branch, changed):
    assert _starts(event, branch, changed)
    jobs = _workflow()["jobs"].values()
    assert [(job["name"], job["runs-on"]) for job in jobs] == [("Analyze (swift, ${{ matrix.part }})", "macos-latest")]
    (job,) = jobs
    assert job["strategy"] == {"fail-fast": False, "matrix": {"part": ["test", "release"]}}
    assert job["timeout-minutes"] <= 15
    assert _step("github/codeql-action/analyze")["with"]["category"] == "/language:swift/${{ matrix.part }}"


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", ("README.md",)),
    ("pull_request", "main", ("services/helper/macos/AGENTS.md",)),
    ("pull_request", "dev", (".github/workflows/codeql-swift.yml",)),
    ("pull_request", "release", (_SWIFT,)),
    ("push", "dev", ("README.md",)),
    ("push", "release", (_SWIFT,)),
    ("workflow_dispatch", "dev", ()),
])
def test_no_run_starts(event, branch, changed):
    assert not _starts(event, branch, changed)


def test_only_pr_push_and_schedule_can_start_swift_analysis():
    assert set(_workflow()["on"]) == {"pull_request", "push", "schedule"}


def test_the_traced_build_compiles_the_helper_package(tmp_path, monkeypatch):
    log = tmp_path / "calls"
    stub = tmp_path / "swift"
    stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CALLS\"\n")
    stub.chmod(0o755)
    monkeypatch.setenv("SWIFT", str(stub))
    monkeypatch.setenv("CALLS", str(log))
    root = Path(__file__).resolve().parents[2]
    subprocess.run(["bash", root / "scripts/ci/codeql_swift_build.sh"], check=True, cwd=root)
    calls = log.read_text().splitlines() if log.exists() else []
    package = str(root / "services/helper/macos/app")
    assert calls == [
        f"test --package-path {package} --disable-keychain",
        f"build --package-path {package} -c release --disable-keychain",
    ]
    job = _workflow()["jobs"]["analyze"]
    steps = job["steps"]
    build = next(s for s in steps if "codeql_swift_build.sh" in s.get("run", ""))
    assert steps.index(_step("github/codeql-action/init")) < steps.index(build) < steps.index(_step("github/codeql-action/analyze"))
    assert build["env"]["PART"] == "${{ matrix.part }}"
    for index, part in enumerate(job["strategy"]["matrix"]["part"]):
        log.write_text("")
        monkeypatch.setenv("PART", part)
        subprocess.run(["bash", "-ec", build["run"]], check=True, cwd=root)
        assert log.read_text().splitlines() == [calls[index]]


def test_only_the_target_compilers_are_traced(tmp_path, monkeypatch):
    """SwiftPM and the compile of Package.swift stay outside CodeQL's tracer; the compilers of the targets do not."""
    def stub(name, body):
        path = tmp_path / name
        path.write_text(f"#!/bin/bash\n{body}\n")
        path.chmod(0o755)
        return path
    log = tmp_path / "calls"
    compiler = stub("swiftc", 'echo "compiled $1" >> "$CALLS"')
    stub("xcrun", f'echo "{compiler}"')
    # macOS drops DYLD variables for its own bash, so read what the wrapper hands to the compiler.
    swift = stub("swift", 'echo "swiftpm ${DYLD_INSERT_LIBRARIES:-untraced}" >> "$CALLS"\n'
                          'grep -c DYLD "$SWIFT_EXEC_MANIFEST" >> "$CALLS"\n'
                          'grep DYLD "$SWIFT_EXEC" >> "$CALLS"\n'
                          '"$SWIFT_EXEC_MANIFEST" manifest\n"$SWIFT_EXEC" target')
    monkeypatch.setenv("PATH", f"{tmp_path}:/usr/bin:/bin")
    monkeypatch.setenv("SWIFT", str(swift))
    monkeypatch.setenv("CALLS", str(log))
    monkeypatch.setenv("SEMMLE_PRELOAD_libtrace", "/tracer")
    root = Path(__file__).resolve().parents[2]
    subprocess.run(["bash", root / "scripts/ci/codeql_swift_build.sh", "release"], check=True, cwd=root)
    assert log.read_text().splitlines() == [
        "swiftpm untraced", "0", "export DYLD_INSERT_LIBRARIES=/tracer", "compiled manifest", "compiled target"]


def test_every_action_is_pinned_to_a_commit():
    for action in ("actions/checkout", "github/codeql-action/init", "github/codeql-action/analyze"):
        assert re.fullmatch(r"[0-9a-f]{40}", _step(action)["uses"].split("@")[1])
