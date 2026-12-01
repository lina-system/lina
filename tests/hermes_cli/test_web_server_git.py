import subprocess
from pathlib import Path

import pytest

from hermes_cli import web_server

pytest.importorskip("starlette.testclient")
from starlette.testclient import TestClient


@pytest.fixture
def client():
    previous = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.auth_required = False
    test_client = TestClient(web_server.app)
    test_client.headers[web_server._SESSION_HEADER_NAME] = web_server._SESSION_TOKEN
    try:
        yield test_client
    finally:
        if previous is None:
            try:
                delattr(web_server.app.state, "auth_required")
            except AttributeError:
                pass
        else:
            web_server.app.state.auth_required = previous


def _git(repo: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True)


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q")
    _git(root, "config", "user.email", "t@example.com")
    _git(root, "config", "user.name", "Test")
    (root / "a.txt").write_text("one\ntwo\n", encoding="utf-8")
    _git(root, "add", "-A")
    _git(root, "commit", "-qm", "init")
    # A tracked modification + a brand-new untracked file (the new-file case the
    # rail/review must surface).
    (root / "a.txt").write_text("one\ntwo\nthree\n", encoding="utf-8")
    (root / "new.py").write_text("print(1)\nprint(2)\n", encoding="utf-8")
    return root


def test_git_endpoints_require_auth(repo):
    unauth = TestClient(web_server.app)

    assert unauth.get("/api/git/status", params={"path": str(repo)}).status_code == 401
    assert unauth.post("/api/git/review/stage", json={"path": str(repo)}).status_code == 401


# ── remote-gateway worktree parity (#81724) ─────────────────────────────────
# The desktop's Electron git ops learned remote-branch conversion and
# no-upstream-tracking base branching; the backend REST mirror (what a remote
# gateway serves) must behave identically or worktree flows break exactly and
# only on remote connections.


def _out(cwd, *args):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


_IDENT = ("-c", "user.email=t@example.com", "-c", "user.name=Test")


def _seed_origin(tmp_path):
    """A bare origin whose `main` and `feature` sit one commit past tag `v0`, plus the work
    repo that pushed it."""
    origin = tmp_path / "origin.git"
    origin.mkdir()
    _git(origin, "init", "-q", "-b", "main", "--bare")
    work = tmp_path / "seed"
    work.mkdir()
    _git(work, "init", "-q", "-b", "main")
    _git(work, *_IDENT, "commit", "-q", "--allow-empty", "-m", "c1")
    _git(work, "tag", "v0")
    _git(work, *_IDENT, "commit", "-q", "--allow-empty", "-m", "c2")
    _git(work, "branch", "feature")
    _git(work, "push", "-q", str(origin), "main", "feature", "v0")
    return origin, work, _out(work, "rev-parse", "HEAD")


def _narrow_clone(tmp_path, *, seed_tracking_ref=False):
    """A tag-pinned narrow clone (--single-branch --branch <tag>) whose remote.origin.fetch
    maps only the tag, the shape older installers made (#125686)."""
    origin, _, tip = _seed_origin(tmp_path)
    clone = tmp_path / "clone"
    _git(tmp_path, "clone", "-q", "--single-branch", "--branch", "v0", str(origin), str(clone))
    if seed_tracking_ref:
        _git(clone, "fetch", "-q", "origin", "+refs/heads/feature:refs/remotes/origin/feature")
    return clone, tip


def _normal_clone(tmp_path):
    origin, _, tip = _seed_origin(tmp_path)
    clone = tmp_path / "normal"
    _git(tmp_path, "clone", "-q", str(origin), str(clone))
    return clone, tip


def _fetch_config(clone):
    return _out(clone, "config", "--get-all", "remote.origin.fetch")


@pytest.mark.parametrize("clone_of", [_narrow_clone, _normal_clone], ids=["narrow", "normal"])
def test_worktree_add_missing_remote_branch_leaves_fetch_config_alone(client, tmp_path, clone_of):
    """A configured refspec whose source is missing makes every later plain `git fetch`
    fail, so a typo'd "origin/<branch>" must never be registered on the remote."""
    clone, _ = clone_of(tmp_path)
    before = _fetch_config(clone)

    resp = client.post(
        "/api/git/worktree/add", json={"path": str(clone), "existingBranch": "origin/typo"},
    )

    assert resp.status_code != 200
    assert _fetch_config(clone) == before
    _git(clone, "fetch", "-q")
