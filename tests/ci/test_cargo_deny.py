"""Run dependency policy workflow steps with local substitutes for external commands."""

import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_JOBS = YAML(typ="safe").load(Path(".github/workflows/cargo-deny.yml"))["jobs"]
_MANIFESTS = ("Cargo.toml", "crates/Cargo.toml")


@pytest.mark.parametrize("path,advisories", [
    ("Cargo.lock", ("Cargo.toml",)), ("crates/Cargo.lock", ("crates/Cargo.toml",)),
    ("deny.toml", _MANIFESTS), ("Cargo.lock\ncrates/Cargo.lock", _MANIFESTS),
    ("crates/Cargo.toml", ()), ("apps/native/Cargo.lock", ()),
])
def test_pr_dependency_checks(tmp_path, path, advisories):
    steps = _JOBS["pull-request"]["steps"]
    changed = next(step for step in steps if step.get("id") == "changed")
    output = tmp_path / "output"
    subprocess.run(["bash", "-ec", 'git() { echo "$CHANGED"; }\n' + changed["run"]],
                   env={"GITHUB_OUTPUT": str(output), "CHANGED": path}, check=True)
    ctx = {"steps": {"changed": {"outputs": dict(line.split("=") for line in output.read_text().splitlines())}}}
    calls = []
    for name in ("Bans and sources", "Advisories", "Replacement workspace advisories"):
        step = next(s for s in steps if s.get("name") == name)
        if not gha.condition(step["if"], ctx):
            continue
        assert not step.get("continue-on-error")
        script = 'cargo-deny() { echo "$*"; [[ "$*" != *"$FAIL"* ]]; }\n' + step["run"]
        result = subprocess.run(["bash", "-ec", script], env={"FAIL": "never"}, cwd=tmp_path,
                                capture_output=True, text=True, check=True)
        calls.extend(result.stdout.splitlines())
        for call in result.stdout.splitlines():
            failed = subprocess.run(["bash", "-ec", script], env={"FAIL": call}, cwd=tmp_path)
            assert failed.returncode != 0
    expected = [f"--locked --manifest-path {m} --config deny.toml check bans sources" for m in _MANIFESTS]
    expected += [f"--locked --manifest-path {m} --config deny.toml check advisories" for m in advisories]
    assert sorted(calls) == sorted(expected)


@pytest.mark.parametrize("root,crates", [(0, 0), (2, 0), (0, 3), (2, 3)])
def test_daily_reports_each_advisory_once_and_fails_for_either_workspace(tmp_path, root, crates):
    step = next(s for s in _JOBS["daily"]["steps"] if "GH_TOKEN" in s.get("env", {}))
    stubs = """
        cargo-deny() {
            echo "$*" >> calls
            if [[ "$*" == *crates/Cargo.toml* ]]; then code=$CRATES; workspace=crates; else code=$ROOT; workspace=root; fi
            if (( code )); then
                for id in shared "$workspace"; do
                    echo '{"type":"diagnostic","fields":{"severity":"error","advisory":{"id":"RUSTSEC-'"$id"'","package":"dep","title":"hit"}}}' >&2
                done
            fi
            return "$code"
        }
        gh() { if [[ "$2" == list ]]; then echo 0; else echo "$*" >> issues; fi; }
    """
    env = dict(RUNNER_TEMP=str(tmp_path), ROOT=str(root), CRATES=str(crates), TRUNK="main", RUN_URL="run")
    result = subprocess.run(["bash", "-ec", stubs + step["run"]], cwd=tmp_path, env=env)
    assert sorted((tmp_path / "calls").read_text().splitlines()) == [
        f"--format json --locked --manifest-path {m} --config deny.toml check advisories" for m in _MANIFESTS
    ]
    assert result.returncode == (root or crates)
    issues = tmp_path / "issues"
    reports = issues.read_text().splitlines() if issues.exists() else []
    expected = {"shared"} if root or crates else set()
    if root:
        expected.add("root")
    if crates:
        expected.add("crates")
    assert len(reports) == len(expected)
    for advisory in expected:
        assert any(f"issue create --title cargo-deny: RUSTSEC-{advisory} in dep" in line for line in reports)
