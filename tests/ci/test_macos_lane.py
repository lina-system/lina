"""The ``macos`` lane of scripts/ci/classify_changes.py.

On a pull request and in the merge queue the lane runs for a macOS-specific
change or the dev-red-fix label. A module a macOS test imports does not.
"""

from __future__ import annotations

import importlib.util
import io
import re
import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("classify_changes", _REPO / "scripts" / "ci" / "classify_changes.py")
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)


def _tree(tmp_path: Path) -> Path:
    tests = tmp_path / "tests" / "pkg"
    tests.mkdir(parents=True)
    (tests / "test_marked.py").write_text(
        "import pytest\nimport alpha.beta\n\n\n@pytest.mark.platforms(\"macos\")\n"
        "def test_x():\n    from gamma import delta\n",
        encoding="utf-8")
    (tests / "test_both.py").write_text(
        "import pytest\n\n@pytest.mark.platforms(\"linux\", \"macos\")\ndef test_y():\n    pass\n",
        encoding="utf-8")
    (tests / "test_linux_only.py").write_text(
        "import pytest\n\n@pytest.mark.platforms(\"linux\")\ndef test_z():\n    pass\n",
        encoding="utf-8")
    (tests / "test_split.py").write_text(
        "import pytest\n\n@pytest.mark.platforms(\"macos\")\ndef test_m():\n    pass\n\n"
        "@pytest.mark.platforms(\"not macos\")\ndef test_n():\n    pass\n",
        encoding="utf-8")
    return tmp_path


@pytest.mark.parametrize("changed", [
    "tests/pkg/test_marked.py",
    "tests/pkg/test_split.py",
    "helper/unlock/Makefile",
    "crates/lina-turn-host/src/lib.rs",
    ".github/workflows/ci.yml",
    "tools/darwin_path.py",
    "gateway/launchd_agent.py",
    "hermes_cli/keychain_store.py",
])
def test_a_macos_specific_change_runs_the_lane(tmp_path, changed):
    assert _mod.macos_lane([changed], root=_tree(tmp_path))


@pytest.mark.parametrize("changed", [
    "alpha/beta.py",
    "gamma/delta.py",
    "tests/pkg/test_both.py",
    "tests/pkg/test_linux_only.py",
    "README.md",
    "hermes_state_reconcile.py",
])
def test_other_changes_skip_the_lane(tmp_path, changed):
    assert not _mod.macos_lane([changed], root=_tree(tmp_path))


def test_the_red_fix_label_and_fail_open_run_the_lane(tmp_path):
    root = _tree(tmp_path)
    assert _mod.macos_lane(["README.md"], red_fix=True, root=root)
    assert _mod.macos_lane([], root=root)


def test_main_emits_the_lane_from_the_label(monkeypatch, capsys):
    monkeypatch.setattr(sys, "stdin", io.StringIO("README.md\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.setattr(_mod, "pull_request_labels", list)
    assert _mod.main() == 0
    assert "macos=false" in capsys.readouterr().out.splitlines()

    monkeypatch.setattr(sys, "stdin", io.StringIO("README.md\n"))
    monkeypatch.setattr(_mod, "pull_request_labels", lambda: [_mod.DEV_RED_FIX_LABEL])
    assert _mod.main() == 0
    assert "macos=true" in capsys.readouterr().out.splitlines()


def test_ci_gates_the_macos_job_on_an_output_detect_declares():
    """An undeclared ``needs.detect.outputs.macos`` reads as "" and skips the job on every PR."""
    yaml = pytest.importorskip("hermes_yaml")
    ci = yaml.safe_load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
    action = yaml.safe_load((_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    gate = ci["jobs"]["macos"]["if"]
    assert "detect" in ci["jobs"]["macos"]["needs"]
    referenced = set(re.findall(r"needs\.detect\.outputs\.(\w+)", gate))
    assert referenced == {"macos"}
    assert "merge_group" in gate
    assert "macos" in ci["jobs"]["detect"]["outputs"] and "macos" in action["outputs"]
