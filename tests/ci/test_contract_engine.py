"""Only an intact executable from the requested build can replace a local build."""

import hashlib
import os
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/contract_engine.sh"


@pytest.mark.parametrize("download", ["failure", "success"])
def test_failed_download_or_broken_archive_requires_a_local_build(tmp_path: Path, download: str) -> None:
    action = SCRIPT.parents[2] / ".github/actions/contract-engine/action.yml"
    steps = YAML(typ="safe").load(action.read_text())["runs"]["steps"]
    [install] = [step["run"] for step in steps if step.get("name") == "Verify the engine or build locally"]
    (tmp_path / "engine").mkdir()
    (tmp_path / "transfer").mkdir()
    (tmp_path / "transfer/engine.tar").write_bytes(b"truncated")
    env = {**os.environ, "DOWNLOAD": download, "EXACT": "false", "MODE": "artifact", "KEY": "build-a"}
    result = subprocess.run(
        ["bash", "-c", "bun() { return 42; }\n" + install], cwd=tmp_path, env=env, check=False, timeout=10,
    )
    assert result.returncode == 42


def test_only_goal_needs_an_engine_when_the_pair_already_passed() -> None:
    workflow = SCRIPT.parents[2] / ".github/workflows/ci.yml"
    jobs = YAML(typ="safe").load(workflow.read_text())["jobs"]
    outputs = {"tested": '["Engine contract"]', "contract": "true", "engine": "false"}
    context = {
        "github": {"event_name": "merge_group"},
        "needs": {"detect": {"result": "success", "outputs": outputs}},
        "__status__": {"cancelled": False},
    }
    consumers = ("engine_talk", "engine_only", "engine_contract_goal", "engine-native-linux-x64")
    assert [job for job in consumers if gha.condition(jobs[job]["if"], context)] == ["engine_contract_goal"]


@pytest.mark.parametrize("damage", ["none", "missing", "mode", "bytes", "key"])
def test_install_contract_engine(tmp_path: Path, damage: str) -> None:
    shared = tmp_path / "shared"
    shared.mkdir()
    binary = shared / "lina-engine"
    binary.write_bytes(b"#!/bin/sh\necho verified\n")
    binary.chmod(0o755)
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    (shared / "manifest").write_text(f"build-a {digest}\n")
    match damage:
        case "missing":
            binary.unlink()
        case "mode":
            binary.chmod(0o644)
        case "bytes":
            binary.write_bytes(b"#!/bin/sh\necho damaged\n")
        case "key":
            (shared / "manifest").write_text(f"build-b {digest}\n")

    result = subprocess.run(["bash", SCRIPT, shared, "build-a"], cwd=tmp_path, check=False, timeout=10)
    installed = tmp_path / "engine/packages/coding-agent/dist/lina-engine"
    if damage == "none":
        assert result.returncode == 0
        assert subprocess.check_output([installed], timeout=5) == b"verified\n"
    else:
        assert result.returncode == 1
        assert not installed.exists()
