"""A seeded origin and clone for the commit-build entry point tests."""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess

_GIT = shutil.which("git")
_BASH = shutil.which("bash")


def _child_env(**overrides: str) -> dict:
    return {**os.environ, **overrides}


def _git(*args: str, cwd: Path) -> str:
    return subprocess.run([_GIT, *args], cwd=cwd, capture_output=True, text=True, check=True).stdout.strip()


def _seed_repo(root: Path) -> tuple[Path, Path]:
    origin = root / "origin"
    origin.mkdir()
    _git("init", "-b", "main", cwd=origin)
    _git("config", "user.email", "ci@example.com", cwd=origin)
    _git("config", "user.name", "ci", cwd=origin)
    (origin / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "0.1.2"\n', encoding="utf-8")
    (origin / "README.md").write_text("seed\n", encoding="utf-8")
    _git("add", "-A", cwd=origin)
    _git("commit", "-m", "seed", cwd=origin)
    clone = root / "clone"
    _git("clone", str(origin), str(clone), cwd=root)
    _git("config", "user.email", "ci@example.com", cwd=clone)
    _git("config", "user.name", "ci", cwd=clone)
    return origin, clone
