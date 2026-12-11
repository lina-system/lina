"""List the checks a merge-queue entry need not run again."""

from __future__ import annotations

import json
import math
import os
import subprocess
from collections.abc import Callable

Api = Callable[[str], object]

def passed_on_this_tree(api: Api, repo: str, base_sha: str, head_sha: str) -> list[str]:
    entry = api(f"repos/{repo}/git/commits/{head_sha}")
    parents = [parent["sha"] for parent in entry["parents"]]
    if len(parents) != 2 or parents[0] != base_sha:
        return []
    pr_head = parents[1]
    if api(f"repos/{repo}/git/commits/{pr_head}")["tree"]["sha"] != entry["tree"]["sha"]:
        return []
    # Check today's dev head: dev only moves forward.
    if api(f"repos/{repo}/compare/{base_sha}...{pr_head}")["behind_by"] != 0:
        return []
    runs, page = [], 1
    while True:
        answer = api(f"repos/{repo}/commits/{pr_head}/check-runs?per_page=100&page={page}")
        runs += answer["check_runs"]
        if not answer["check_runs"] or len(runs) >= answer["total_count"]:
            break
        page += 1
    if len(runs) != answer["total_count"]:
        return []
    ours = [run for run in runs if run["app"]["slug"] == "github-actions"]
    red = {run["name"] for run in ours if run["conclusion"] != "success"}
    return sorted({run["name"] for run in ours} - red)

def _gh(path: str) -> object:
    return json.loads(subprocess.run(["gh", "api", path], check=True, capture_output=True, text=True, timeout=30).stdout)

def main() -> int:
    tested: list[str] = []
    if os.environ.get("EVENT_NAME") == "merge_group":
        try:
            tested = passed_on_this_tree(_gh, os.environ["REPO"], os.environ["BASE_SHA"], os.environ["HEAD_SHA"])
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
            print(f"::warning::could not tell what this entry already passed, so every job runs: {error!r}")
    out = f"tested={json.dumps(tested)}"
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
