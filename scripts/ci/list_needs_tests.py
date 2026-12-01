#!/usr/bin/env python3
"""List the test files whose needs() markers name any of the given needs.

Used by the machine-needs job of ``.github/workflows/ci.yml``: Docker, systemd and tmux
exist on GitHub's image and not on the project's runners, so the slices skip those tests
and this job runs them on a lane that promises them (``--provides``).

Like ``list_os_marked_tests.py`` this only decides which files the lane imports;
``-m needs`` and the conftest's per-test skips decide which tests run. The scan is the
runner's own (``scripts/run_tests_parallel.declared_needs``), so the lane and the
runner's "SKIPPED on this machine" note read markers the same way.

Usage:
    python scripts/ci/list_needs_tests.py docker,systemd,tmux [tests_root]

Prints one path per line (POSIX separators), sorted. Exits 2 on an unknown need and
1 when no file matches: an empty list would turn the job into a green run of nothing.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.run_tests_parallel import declared_needs
from tests._fixtures.machine_needs import NEEDS


def files_needing(needs: set[str], root: Path) -> list[Path]:
    """Every ``test_*.py`` under *root* that declares one of *needs*."""
    hits: list[Path] = []
    # os.walk, not Path.rglob: rglob raises when a directory vanishes mid-scan.
    for dirpath, _dirnames, filenames in os.walk(root):
        for fname in filenames:
            if not (fname.startswith("test_") and fname.endswith(".py")):
                continue
            path = Path(dirpath) / fname
            try:
                text = path.read_text(encoding="utf-8-sig", errors="replace")
            except OSError:
                continue
            if declared_needs(text) & needs:
                hits.append(path)
    return sorted(hits)


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    needs = {name.strip() for name in argv[1].split(",") if name.strip()}
    unknown = sorted(needs - set(NEEDS))
    if unknown or not needs:
        print(f"unknown need {', '.join(unknown) or '(none)'}; known: {', '.join(sorted(NEEDS))}",
              file=sys.stderr)
        return 2
    root = Path(argv[2]) if len(argv) > 2 else Path("tests")
    if not root.is_dir():
        print(f"no such directory: {root}", file=sys.stderr)
        return 2
    hits = files_needing(needs, root)
    for path in hits:
        print(path.as_posix())
    if not hits:
        print(f"no test file under {root} declares needs {', '.join(sorted(needs))}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
