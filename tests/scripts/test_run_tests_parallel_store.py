"""``--no-store``: a CI lane whose tests use no memory store runs without Postgres (#1717).

Without the flag a CI run that cannot start Postgres fails before any test. With it no Postgres
starts, and a test that does use the store fails instead of skipping.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def _run_ci(probe: Path, *flags: str) -> subprocess.CompletedProcess:
    env = {k: v for k, v in os.environ.items() if k not in ("LINA_TEST_PG_DSN", "LINA_TEST_PG_UNAVAILABLE")}
    env.update(CI="true", PYTHONPATH=str(REPO), PYTEST_DISABLE_PLUGIN_AUTOLOAD="1")
    return subprocess.run(
        [sys.executable, str(REPO / "scripts" / "run_tests_parallel.py"), "--paths", str(probe),
         "-j", "1", "--file-timeout", "60", *flags],
        cwd=probe, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        stdin=subprocess.DEVNULL, encoding="utf-8", errors="replace", timeout=120, check=False,
    )


def test_a_ci_run_with_no_store_runs_store_free_tests_without_postgres(tmp_path):
    probe = tmp_path / "probe"
    probe.mkdir()
    (probe / "test_plain.py").write_text("def test_plain():\n    assert True\n", encoding="utf-8")

    proc = _run_ci(probe, "--no-store")

    assert proc.returncode == 0, proc.stdout
    assert "Postgres from" not in proc.stdout
    assert "1 tests passed, 0 failed" in proc.stdout, proc.stdout


def test_a_ci_run_with_no_store_fails_a_test_that_uses_the_store(tmp_path):
    probe = tmp_path / "probe"
    probe.mkdir()
    (probe / "test_store.py").write_text(
        "from tests._fixtures.memory_store import PROCESS_STORE\n\n"
        "def test_store():\n    PROCESS_STORE.app_dsn()\n",
        encoding="utf-8")

    proc = _run_ci(probe, "--no-store")

    assert proc.returncode == 1, proc.stdout
    assert "StoreUnavailableError: this run was started with --no-store" in proc.stdout
    assert "0 tests passed, 1 failed" in proc.stdout, proc.stdout
