#!/usr/bin/env python3
"""Check license files and headers in ``plugins/context_engine/lcm-x``.

The tree is LINA's own code. Nothing is pulled from an upstream. Each upstream
LICENSE, COPYING and NOTICE file must still match the newest ``git subtree`` squash
under the prefix, and each copyright or SPDX header line must still be at the top
of that file. LCM-X is MIT, so there is no modification notice.

    python scripts/ci/check_lcm_x_subtree.py

Exit codes: 0 = clean, 1 = at least one finding, 2 = git or usage error.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from scripts.ci.subtree_check import GitError, check_files, newest_squash, upstream_blobs

PREFIX = "plugins/context_engine/lcm-x"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--rev", default="HEAD", help="history searched for the subtree squash")
    args = parser.parse_args(argv)
    try:
        squash = newest_squash(args.repo, args.rev, PREFIX)
        if squash is None:
            findings = [f"no git subtree squash for {PREFIX} is reachable from {args.rev}"]
        else:
            findings = check_files(args.repo / PREFIX, upstream_blobs(args.repo, squash[0]), PREFIX)
    except GitError as exc:
        print(f"check_lcm_x_subtree: {exc}", file=sys.stderr)
        return 2
    for finding in findings:
        print(f"::error::{finding}" if "GITHUB_ACTIONS" in os.environ else finding)
    if findings:
        return 1
    print(f"{PREFIX}: license files and headers are consistent")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
