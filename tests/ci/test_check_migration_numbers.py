from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_migration_numbers.py"
DIR = "storage/postgres/migrations"


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        stdin=subprocess.DEVNULL,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, (args, proc.stderr)
    return proc.stdout.strip()


def _commit(repo: Path, files: dict[str, str | None], msg: str = "step") -> str:
    for rel, data in files.items():
        path = repo / rel
        if data is None:
            _git(repo, "rm", "-q", "--", rel)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data, encoding="utf-8")
        _git(repo, "add", "--", rel)
    _git(repo, "commit", "-q", "--allow-empty", "-m", msg)
    return _git(repo, "rev-parse", "HEAD")


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _git(root, "config", "user.email", "t@example.com")
    _git(root, "config", "user.name", "t")
    _commit(root, {f"{DIR}/0118_work_secret_uses.sql": "SELECT 1;\n"}, "base")
    return root


def _run(repo: Path, base: str, head: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "--repo",
            str(repo),
            "--base",
            base,
            "--head",
            head,
        ],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )


def test_a_number_above_the_base_passes(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(repo, {f"{DIR}/0119_next.sql": "SELECT 2;\n"})
    proc = _run(repo, base, head)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "above 0118" in proc.stdout


def test_a_number_below_the_base_names_the_file_and_the_number_to_go_above(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(repo, {f"{DIR}/0117_todo_note.sql": "SELECT 2;\n"})
    proc = _run(repo, base, head)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"{DIR}/0117_todo_note.sql" in proc.stdout
    assert "number it above 0118" in proc.stdout


def test_a_number_equal_to_the_highest_fails(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(repo, {f"{DIR}/0118_other.sql": "SELECT 2;\n"})
    proc = _run(repo, base, head)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "number it above 0118" in proc.stdout
    assert f"{DIR}/0118_other.sql" in proc.stdout


def test_the_ceiling_is_the_highest_number_on_the_base(repo: Path):
    base = _commit(repo, {f"{DIR}/0119_ahead.sql": "SELECT 2;\n"}, "ahead")
    head = _commit(repo, {f"{DIR}/0117_todo_note.sql": "SELECT 3;\n"})
    proc = _run(repo, base, head)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "number it above 0119" in proc.stdout
    assert "above 0118" not in proc.stdout


def test_two_files_with_one_number_fail(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(
        repo,
        {
            f"{DIR}/0120_one.sql": "SELECT 2;\n",
            f"{DIR}/0120_two.sql": "SELECT 3;\n",
        },
    )
    proc = _run(repo, base, head)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert (
        f"{DIR}/0120_one.sql and {DIR}/0120_two.sql share the number 0120"
        in proc.stdout
    )
    assert "number it above" not in proc.stdout


def test_a_gap_above_the_highest_passes(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(repo, {f"{DIR}/0120_next.sql": "SELECT 2;\n"})
    proc = _run(repo, base, head)
    assert proc.returncode == 0, proc.stdout + proc.stderr


def test_an_unrelated_change_passes(repo: Path):
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(
        repo,
        {
            f"{DIR}/0118_work_secret_uses.sql": "SELECT 1;\n-- note\n",
            f"{DIR}/README.md": "notes\n",
            f"{DIR}/0117_Not_A_Migration.sql": "SELECT 9;\n",
            "docs/note.md": "x\n",
        },
    )
    proc = _run(repo, base, head)
    assert proc.returncode == 0, proc.stdout + proc.stderr


def test_an_empty_base_accepts_one_file_and_rejects_a_shared_number(repo: Path):
    empty = _commit(repo, {f"{DIR}/0118_work_secret_uses.sql": None}, "clear")
    one = _commit(repo, {f"{DIR}/0001_memory_messages.sql": "SELECT 1;\n"})
    proc = _run(repo, empty, one)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    two = _commit(repo, {f"{DIR}/0001_other.sql": "SELECT 2;\n"})
    proc = _run(repo, empty, two)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert "share the number 0001" in proc.stdout


def test_a_bad_revision_is_a_usage_error(repo: Path):
    proc = _run(repo, "no-such-rev", "HEAD")
    assert proc.returncode == 2, proc.stdout + proc.stderr
    assert "check_migration_numbers:" in proc.stderr
