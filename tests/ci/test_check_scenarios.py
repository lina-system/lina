"""scripts/ci/check_scenarios.py: an official scenario's ID and version mean one definition across releases."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_scenarios.py"
DIR = "toolbox/scenarios"
RETIRED = f"{DIR}/retired.txt"


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=repo, env=_env(), check=True, capture_output=True, stdin=subprocess.DEVNULL, timeout=60)


def _commit(repo: Path, files: dict[str, str | None]) -> None:
    for rel, text in files.items():
        path = repo / rel
        if text is None:
            path.unlink()
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "--allow-empty", "-m", "step")


def _definition(name: str, version: int, summary: str = "Compares.") -> dict[str, str | None]:
    return {f"{DIR}/{name}.yaml": f"id: {name}\nversion: {version}\nsummary: {summary}\n"}


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    """A first release that offers `kept` and `dropped` and retired `gone` before it."""
    _git(tmp_path, "init", "-q", "-b", "main")
    _git(tmp_path, "config", "user.email", "t@example.com")
    _git(tmp_path, "config", "user.name", "t")
    _commit(tmp_path, {**_definition("kept", 1), **_definition("dropped", 1), RETIRED: "# Removed\ngone\n"})
    return tmp_path


def _run(repo: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    args = [sys.executable, str(SCRIPT), "--repo", str(repo), *extra]
    return subprocess.run(args, env=_env(), capture_output=True, text=True, timeout=60, check=False)


def test_a_release_that_adds_changes_and_retires_passes(repo: Path):
    _commit(repo, {
        **_definition("added", 1),
        **_definition("kept", 2, "Compares more."),
        f"{DIR}/dropped.yaml": None,
        f"{DIR}/README.md": "# Official scenarios\n",
        RETIRED: "gone\ndropped\n",
    })
    done = _run(repo)
    assert done.returncode == 0, done.stdout + done.stderr
    assert "2 definition(s), 2 retired" in done.stdout


def test_a_base_without_a_catalog_passes(tmp_path: Path):
    _git(tmp_path, "init", "-q", "-b", "main")
    _git(tmp_path, "config", "user.email", "t@example.com")
    _git(tmp_path, "config", "user.name", "t")
    _commit(tmp_path, {})
    _commit(tmp_path, {**_definition("added", 1), RETIRED: ""})
    done = _run(tmp_path)
    assert done.returncode == 0, done.stdout + done.stderr
    assert _run(tmp_path, "--base", "nowhere").returncode == 2, "an unread base is an error, never a pass"


@pytest.mark.parametrize(
    ("change", "finding"),
    [
        ({f"{DIR}/dropped.yaml": None}, "dropped was removed"),
        ({RETIRED: ""}, "gone was retired and stays"),
        ({**_definition("gone", 1), RETIRED: ""}, "gone.yaml uses a retired ID"),
        ({RETIRED: "gone\nkept\n"}, "kept.yaml uses a retired ID"),
        (_definition("kept", 1, "Does something else."), "raise its version above 1"),
        ({f"{DIR}/kept.yaml": "id: kept\n"}, "kept.yaml has no line `version: <number>`"),
        ({f"{DIR}/added.yml": "id: added\nversion: 1\n"}, "added.yml is not shipped"),
        ({f"{DIR}/.yaml": "id: added\nversion: 1\n"}, "/.yaml is not shipped"),
        ({f"{DIR}/README.md/added.yaml": "id: added\nversion: 1\n"}, "README.md is not shipped"),
    ],
)
def test_a_change_that_makes_an_id_or_a_version_mean_two_things_fails(repo: Path, change: dict[str, str | None], finding: str):
    _commit(repo, change)
    done = _run(repo)
    assert done.returncode == 1, done.stdout + done.stderr
    assert finding in done.stdout


def test_a_link_in_place_of_a_file_fails(repo: Path):
    (repo / "elsewhere.txt").write_text("gone\n", encoding="utf-8")
    (repo / RETIRED).unlink()
    (repo / RETIRED).symlink_to("../../elsewhere.txt")
    _commit(repo, {})
    done = _run(repo)
    assert done.returncode == 1, done.stdout + done.stderr
    assert "retired.txt is not shipped" in done.stdout


def test_undoing_a_change_takes_a_new_version_and_keeps_the_retired_id(repo: Path):
    _commit(repo, {**_definition("kept", 2, "Compares more."), f"{DIR}/dropped.yaml": None, RETIRED: "gone\ndropped\n"})

    _commit(repo, {**_definition("kept", 1), **_definition("dropped", 1), RETIRED: "gone\n"})
    done = _run(repo)
    assert done.returncode == 1
    assert "raise its version above 2" in done.stdout
    assert "dropped.yaml uses a retired ID" in done.stdout

    _commit(repo, {**_definition("kept", 3), f"{DIR}/dropped.yaml": None, RETIRED: "gone\ndropped\n"})
    assert _run(repo, "--base", "HEAD~2").returncode == 0
