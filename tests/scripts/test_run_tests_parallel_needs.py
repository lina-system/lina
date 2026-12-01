"""A lane says what it provides; a need it promises cannot turn into a skip.

A ``needs("docker")`` marker skips a test where the machine has no Docker.
That is right on a laptop and on the project's runners, but if the one CI job
meant to run those tests lost Docker too, every lane would skip them and stay
green. So a lane promises its needs with ``--provides`` and fails at once when
one is missing, and a run that skips declared needs says so in its summary.

Each case drives the real runner with a PATH it builds itself, so "docker is
absent" (or present) holds on every machine, not just this one.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
RUNNER = REPO_ROOT / "scripts" / "run_tests_parallel.py"

# The suite's conftest applies needs() through needs_gate_reason; the probe runs
# outside tests/, so its own conftest wires the same function in.
_PROBE_CONFTEST = """\
import pytest

from tests._fixtures.machine_needs import needs_gate_reason


def pytest_configure(config):
    config.addinivalue_line("markers", "needs(*needs): what the test needs from the machine")


def pytest_collection_modifyitems(config, items):
    for item in items:
        reason = needs_gate_reason(item)
        if reason is not None:
            item.add_marker(pytest.mark.skip(reason=reason))
"""


def _probe(tmp_path: Path) -> tuple[Path, Path]:
    """A test file that needs Docker and leaves a receipt when it runs."""
    probe = tmp_path / "probe"
    probe.mkdir()
    receipt = tmp_path / "ran"
    (probe / "conftest.py").write_text(_PROBE_CONFTEST, encoding="utf-8")
    # Spelt so the text scan does not count this file as declaring Docker itself.
    marker = "needs"
    (probe / "test_needs_docker.py").write_text(
        "from pathlib import Path\n\nimport pytest\n\n\n"
        f'@pytest.mark.{marker}("docker")\n'
        f"def test_uses_docker():\n    Path({str(receipt)!r}).touch()\n",
        encoding="utf-8",
    )
    return probe, receipt


def _run(probe: Path, path_dir: Path, *extra: str) -> subprocess.CompletedProcess:
    env = {
        **os.environ,
        "PATH": str(path_dir),
        "PYTHONPATH": str(REPO_ROOT),
        # The probe touches no store; this keeps the runner from starting one.
        "LINA_TEST_PG_DSN": os.environ.get("LINA_TEST_PG_DSN") or "host=unused",
    }
    return subprocess.run(
        [sys.executable, str(RUNNER), "--paths", str(probe), "-j", "1", "--file-timeout", "60", *extra],
        cwd=probe, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        encoding="utf-8", errors="replace", timeout=120, check=False,
    )


def _empty_path(tmp_path: Path) -> Path:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    return bin_dir


def test_a_lane_fails_before_any_test_when_a_need_it_promises_is_missing(tmp_path: Path) -> None:
    probe, receipt = _probe(tmp_path)

    proc = _run(probe, _empty_path(tmp_path), "--provides", "node,docker")

    assert proc.returncode == 1, proc.stdout
    assert "promises docker" in proc.stdout and "docker not on PATH" in proc.stdout, proc.stdout
    assert "Discovered" not in proc.stdout
    assert not receipt.exists()


def test_without_the_promise_the_test_skips_and_the_summary_names_the_need(tmp_path: Path) -> None:
    probe, receipt = _probe(tmp_path)

    proc = _run(probe, _empty_path(tmp_path))

    assert proc.returncode == 0, proc.stdout
    assert "1 skipped" in proc.stdout, proc.stdout
    assert not receipt.exists()
    assert (
        "needs('docker') tests (in 1 file) were SKIPPED on this machine (docker not on PATH)"
        in proc.stdout
    ), proc.stdout


@pytest.mark.platforms("posix")
def test_a_promised_need_that_is_present_runs_the_test(tmp_path: Path) -> None:
    """A shell script that answers ``docker info`` stands in for a running Docker."""
    probe, receipt = _probe(tmp_path)
    bin_dir = _empty_path(tmp_path)
    docker = bin_dir / "docker"
    docker.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    docker.chmod(0o755)

    proc = _run(probe, bin_dir, "--provides", "docker")

    assert proc.returncode == 0, proc.stdout
    assert receipt.exists(), proc.stdout
    assert "SKIPPED on this machine" not in proc.stdout


def test_an_unknown_need_is_a_usage_error(tmp_path: Path) -> None:
    probe, receipt = _probe(tmp_path)

    proc = _run(probe, _empty_path(tmp_path), "--provides", "dokcer")

    assert proc.returncode == 2, proc.stdout
    assert "dokcer" in proc.stdout and "docker, gh, node, systemd, tmux" in proc.stdout, proc.stdout
    assert not receipt.exists()
