"""Pinned upstream copies stay unread outside the hash check (lina#1479)."""

from __future__ import annotations

import os
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ROOTS = ("crates", "scripts")
NEEDLES = ("paperthin/upstream", "pstack/upstream")
ALLOWLIST = {
    "scripts/ci/check_upstream_copies.sh",
    "scripts/vendored_subtrees.py",
    "scripts/code_health/config.py",
}
PRUNE = {"target", "__pycache__", ".git", "node_modules"}


def test_crates_and_scripts_do_not_name_upstream_copies():
    hits: list[str] = []
    for root_name in ROOTS:
        for dirpath, dirnames, filenames in os.walk(REPO_ROOT / root_name):
            dirnames[:] = [name for name in dirnames if name not in PRUNE]
            for filename in filenames:
                path = Path(dirpath) / filename
                rel = path.relative_to(REPO_ROOT).as_posix()
                if rel in ALLOWLIST:
                    continue
                with path.open("rb") as handle:
                    head = handle.read(8192)
                    if b"\0" in head:
                        continue
                    raw = head + handle.read()
                try:
                    text = raw.decode("utf-8")
                except UnicodeDecodeError:
                    continue
                for lineno, line in enumerate(text.splitlines(), start=1):
                    if any(needle in line for needle in NEEDLES):
                        hits.append(f"{rel}:{lineno}")
    assert hits == [], "\n".join(hits)
