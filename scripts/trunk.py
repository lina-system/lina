"""Resolve the default comparison ref without changing the checkout."""

import json
import os
import subprocess
from pathlib import Path


def default_ref(root: Path) -> str:
    if subprocess.run(["git", "rev-parse", "--verify", "--quiet", "refs/remotes/origin/HEAD"],
                      cwd=root, stdout=subprocess.DEVNULL).returncode == 0:
        return "origin/HEAD"
    # A targeted Actions fetch can leave origin/HEAD unset.
    if event := os.environ.get("GITHUB_EVENT_PATH"):
        payload = json.loads(Path(event).read_text(encoding="utf-8-sig"))
        if branch := payload.get("repository", {}).get("default_branch"):
            return f"origin/{branch}"
    return "origin/main"
