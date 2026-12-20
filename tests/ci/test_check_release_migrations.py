from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_release_migrations.py"
DIR = "storage/postgres/migrations"
LEGACY_DIR = "services/store/migrations"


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
    _commit(root, {f"{DIR}/0001_init.sql": "SELECT 1;\n"}, "release 1")
    return root


def _run(repo: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--repo", str(repo), *extra],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )


def test_adding_a_new_migration_after_a_release_tag_passes(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0002_next.sql": "SELECT 2;\n"}, "add migration")
    proc = _run(repo)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "v0.0.1-alpha.1" in proc.stdout
    assert "1 added" in proc.stdout


def test_modifying_a_released_migration_fails_and_names_file_and_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0001_init.sql": "SELECT 1;\n-- edited\n"}, "edit released")
    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0001_init.sql::" in proc.stdout
    assert "v0.0.1-alpha.1" in proc.stdout
    assert "modified" in proc.stdout


def test_deleting_a_released_migration_fails_and_names_file_and_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0001_init.sql": None}, "delete released")
    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0001_init.sql::" in proc.stdout
    assert "v0.0.1-alpha.1" in proc.stdout
    assert "deleted or renamed" in proc.stdout


def test_renaming_a_released_migration_fails_and_names_file_and_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(
        repo,
        {
            f"{DIR}/0001_init.sql": None,
            f"{DIR}/0001_renamed.sql": "SELECT 1;\n",
        },
        "rename released",
    )
    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0001_init.sql::" in proc.stdout
    assert "v0.0.1-alpha.1" in proc.stdout
    assert "deleted or renamed" in proc.stdout


def test_tagged_head_compares_against_previous_release_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0002_second.sql": "SELECT 2;\n"}, "release 2")
    _git(repo, "tag", "-a", "v0.0.1-alpha.1.1", "-m", "second release")

    proc = _run(repo)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "v0.0.1-alpha.1" in proc.stdout
    assert "v0.0.1-alpha.1.1" not in proc.stdout

    _commit(repo, {f"{DIR}/0002_second.sql": "SELECT 99;\n"}, "tamper before release 3")
    _git(repo, "tag", "v0.0.1-alpha.2")
    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0002_second.sql::" in proc.stdout
    assert "v0.0.1-alpha.1.1" in proc.stdout


def test_auto_selects_latest_semver_release_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0002_patch.sql": "SELECT 2;\n"}, "patch release")
    _git(repo, "tag", "v0.0.1-alpha.1.1")
    _commit(repo, {f"{DIR}/0002_patch.sql": "SELECT 200;\n"}, "mutate patch migration")

    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0002_patch.sql::" in proc.stdout
    assert "v0.0.1-alpha.1.1" in proc.stdout


def test_missing_tag_fails_closed_unless_allowed(repo: Path):
    _commit(repo, {f"{DIR}/0002_next.sql": "SELECT 2;\n"}, "untagged")

    proc = _run(repo)
    assert proc.returncode == 2, proc.stdout + proc.stderr
    assert "no prior v* release tag found" in proc.stderr

    allowed = _run(repo, "--allow-missing-tag")
    assert allowed.returncode == 0, allowed.stdout + allowed.stderr
    assert "skipped" in allowed.stdout

    bad_explicit = _run(repo, "--tag", "v9.9.9", "--allow-missing-tag")
    assert bad_explicit.returncode == 2, bad_explicit.stdout + bad_explicit.stderr


def test_explicit_tag_override_and_non_migration_files_ignored(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0002_second.sql": "SELECT 2;\n"}, "second")
    _git(repo, "tag", "v0.0.1-alpha.2")
    _commit(
        repo,
        {
            f"{DIR}/0002_second.sql": "SELECT 99;\n",
            f"{DIR}/README.md": "notes\n",
        },
        "modify second and add readme",
    )

    against_first = _run(repo, "--tag", "v0.0.1-alpha.1")
    assert against_first.returncode == 0, against_first.stdout + against_first.stderr
    assert "v0.0.1-alpha.1" in against_first.stdout

    against_second = _run(repo, "--tag", "v0.0.1-alpha.2")
    assert against_second.returncode == 1, against_second.stdout + against_second.stderr
    assert f"::error file={DIR}/0002_second.sql::" in against_second.stdout


def test_data_removing_migration_in_release_interval_fails_against_previous_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0002_purge.sql": "DELETE FROM memories;\n"}, "merged on dev")
    _commit(repo, {"Cargo.toml": "version = 2\n"}, "version bump merged on dev")
    _git(repo, "branch", "dev")

    same_commit = subprocess.run(
        [sys.executable, str(SCRIPT.parent / "check_migration_data.py"), "--repo", str(repo), "--base", "dev"],
        cwd=repo, env=_env(), capture_output=True, text=True, encoding="utf-8", timeout=60, check=False,
    )
    assert same_commit.returncode == 0, same_commit.stdout + same_commit.stderr
    assert "0 added migration(s)" in same_commit.stdout

    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={DIR}/0002_purge.sql,line=1::" in proc.stdout
    assert "DELETE" in proc.stdout


def test_misnumbered_migration_in_release_interval_fails_against_previous_tag(repo: Path):
    _git(repo, "tag", "v0.0.1-alpha.1")
    _commit(repo, {f"{DIR}/0001_late.sql": "SELECT 2;\n"}, "merged on dev")

    proc = _run(repo)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"{DIR}/0001_late.sql is numbered 0001, at or below 0001" in proc.stdout


def test_real_repository_checkout_passes():
    proc = _run(REPO)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "unchanged" in proc.stdout


def test_moving_released_migrations_from_legacy_dir_preserves_immutability_checks(tmp_path: Path):
    root = tmp_path / "legacy_repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _git(root, "config", "user.email", "t@example.com")
    _git(root, "config", "user.name", "t")
    _commit(root, {f"{LEGACY_DIR}/0001_init.sql": "SELECT 1;\n"}, "legacy release")
    _git(root, "tag", "v0.1.0-alpha.1")

    _commit(
        root,
        {
            f"{LEGACY_DIR}/0001_init.sql": None,
            f"{DIR}/0001_init.sql": "SELECT 1;\n",
        },
        "move verbatim",
    )
    moved_ok = _run(root)
    assert moved_ok.returncode == 0, moved_ok.stdout + moved_ok.stderr
    assert "0 added" in moved_ok.stdout

    _commit(root, {f"{DIR}/0001_init.sql": "SELECT 1;\n-- edited\n"}, "modify moved")
    modified = _run(root)
    assert modified.returncode == 1, modified.stdout + modified.stderr
    assert f"::error file={DIR}/0001_init.sql::" in modified.stdout
    assert "modified" in modified.stdout

    _commit(
        root,
        {
            f"{DIR}/0001_init.sql": None,
            f"{DIR}/0001_renamed.sql": "SELECT 1;\n",
        },
        "rename moved",
    )
    renamed = _run(root)
    assert renamed.returncode == 1, renamed.stdout + renamed.stderr
    assert f"::error file={LEGACY_DIR}/0001_init.sql::" in renamed.stdout
    assert "deleted or renamed" in renamed.stdout
