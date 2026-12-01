"""The upgrade suites start from the previous LINA release (lina#1209).

``tests/e2e/core/upgrade/test_upgrade_path.py`` parks its origin at release N-1, the nearest LINA
release tag before HEAD. Upstream's CalVer glob never matched LINA's ``v0.0.1-alpha.YYYYMMDD.N``
tags, so the whole module skipped itself. These tests build a throwaway repository.
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.e2e.core.upgrade import _helpers as H

pytestmark = pytest.mark.skipif(shutil.which("git") is None, reason="git required")


def _git(repo: Path, *args: str) -> None:
    env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
           "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
    subprocess.run(["git", *args], cwd=repo, env=env, check=True, capture_output=True)


def _commit(repo: Path, tag: str | None = None) -> None:
    _git(repo, "commit", "-q", "--allow-empty", "-m", tag or "change")
    if tag:
        _git(repo, "tag", "-a", tag, "-m", tag)


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    _git(tmp_path, "init", "-q", "-b", "dev")
    return tmp_path


def test_previous_release_is_the_nearest_lina_tag_before_head(repo):
    _commit(repo, "v0.0.1-alpha.20261101.1")
    _commit(repo, "v0.0.1-alpha.20261102.1")
    _commit(repo, "v2026.9.24")  # an upstream Hermes CalVer tag is not a LINA release
    _commit(repo)

    assert H.previous_release(repo) == "v0.0.1-alpha.20261102.1"
    assert H.previous_release(repo, "HEAD~3") == "v0.0.1-alpha.20261101.1"


def test_no_lina_tag_before_head_means_no_base(repo):
    _commit(repo, "v2026.9.24")
    _commit(repo)
    _commit(repo, "v0.0.1-alpha.20261102.1")  # HEAD itself is not before HEAD

    assert H.previous_release(repo) is None


def test_a_git_journey_without_a_previous_release_skips_with_the_reason(monkeypatch):
    from tests.e2e.core.upgrade.git import _git_world as G

    monkeypatch.setattr(H, "previous_release", lambda *_: None)
    with pytest.raises(pytest.skip.Exception, match="no LINA release tag"):
        G.n1_tag()
