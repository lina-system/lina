"""scripts/engine-upstream-pr.sh on real temp repositories: a weekly upstream merge into engine/.

The provider sign-in check is the engine's own (engine/lina/checks/provider-login.ts, tested by the
engine lane); here a stand-in `bun` on PATH plays it, flagging any file that holds SIGN_IN_FLOW.
"""

from __future__ import annotations

import os
import stat
import subprocess
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "engine-upstream-pr.sh"

FAKE_CHECK = """#!/usr/bin/env bash
# Stand-in for `bun lina/checks/provider-login.ts`, run from engine/.
grep -rl --exclude-dir=lina SIGN_IN_FLOW . | sed 's|^\\./||; s|$|: fake-login: remove it|'
exit 0
"""


def _env(bin_dir: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_AUTHOR_NAME="t",
               GIT_AUTHOR_EMAIL="t@example.com", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com",
               PATH=f"{bin_dir}{os.pathsep}{env['PATH']}")
    return env


def _run(cwd: Path, env: dict[str, str], *args: str) -> str:
    proc = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=120, check=False)
    assert proc.returncode == 0, (args, proc.stdout, proc.stderr)
    return proc.stdout


def _write(root: Path, files: dict[str, str]) -> None:
    for rel, text in files.items():
        (root / rel).parent.mkdir(parents=True, exist_ok=True)
        (root / rel).write_text(text, encoding="utf-8")


def test_a_weekly_merge_drops_sign_in_paths_and_lists_conflicts(tmp_path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "bun").write_text(FAKE_CHECK, encoding="utf-8")
    (bin_dir / "bun").chmod(stat.S_IRWXU)
    env = _env(bin_dir)
    git = lambda cwd, *a: _run(cwd, env, "git", *a)  # noqa: E731

    upstream = tmp_path / "upstream"
    upstream.mkdir()
    git(upstream, "init", "-q", "-b", "main")
    _write(upstream, {"Cargo.toml": 'version = "1.0.0"\n', "a.ts": "a1\n", "b.ts": "b1\n",
                      "login/acme.ts": "SIGN_IN_FLOW v1\n"})
    git(upstream, "add", "-A")
    git(upstream, "commit", "-q", "-m", "one")
    first = git(upstream, "rev-parse", "HEAD").strip()

    origin = tmp_path / "origin.git"
    git(tmp_path, "init", "-q", "--bare", str(origin))
    lina = tmp_path / "lina"
    lina.mkdir()
    git(lina, "init", "-q", "-b", "dev")
    _write(lina, {"README.md": "lina\n"})
    git(lina, "add", "-A")
    git(lina, "commit", "-q", "-m", "root")
    git(lina, "subtree", "add", "-q", "--squash", "--prefix", "engine", str(upstream), "main")
    _write(lina, {"engine/UPSTREAM": f"repository: {upstream}\nbranch: main\ncommit: {first}\n",
                  "engine/b.ts": "b-lina\n"})
    git(lina, "rm", "-q", "engine/login/acme.ts")
    git(lina, "add", "-A")
    git(lina, "commit", "-q", "-m", "LINA's engine changes")
    git(lina, "remote", "add", "origin", str(origin))
    git(lina, "push", "-q", "origin", "dev")

    _write(upstream, {"Cargo.toml": 'version = "1.1.0"\n', "a.ts": "a2\n", "b.ts": "b-upstream\n",
                      "login/acme.ts": "SIGN_IN_FLOW v2\n", "login/newco.ts": "SIGN_IN_FLOW\n"})
    git(upstream, "add", "-A")
    git(upstream, "commit", "-q", "-m", "two")
    second = git(upstream, "rev-parse", "HEAD").strip()

    body = _run(lina, env, "bash", str(SCRIPT), "--no-push", "--no-test")

    branch = f"engine/upstream-{second[:12]}"
    show = lambda rel: git(lina, "show", f"{branch}:{rel}")  # noqa: E731
    assert show("engine/a.ts") == "a2\n"
    assert "<<<<<<<" in show("engine/b.ts")
    tree = git(lina, "ls-tree", "-r", "--name-only", branch)
    assert "engine/login/acme.ts" not in tree
    assert "engine/login/newco.ts" not in tree
    assert f"commit: {second} (version 1.1.0)" in show("engine/UPSTREAM")
    conflicts, dropped = body.split("## Conflicts")[1].split("## Dropped sign-in paths")
    assert "engine/b.ts" in conflicts
    assert "engine/login/acme.ts (deleted in LINA, changed upstream)" in dropped
    assert "engine/login/newco.ts (fake-login: remove it)" in dropped
    assert git(lina, "ls-remote", "--heads", "origin").count("refs/heads/") == 1
    assert git(lina, "rev-parse", "dev") == git(lina, "rev-parse", "origin/dev")
