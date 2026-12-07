"""List the checks a merge-queue entry need not run again.

A queue entry is a merge commit of the dev head and one pull request head. When the pull request
head already contains that dev head, the merge adds nothing: the entry has the tree of the pull
request head, and the pull request's own run tested that same tree. A check that passed there
would run the same commands on the same files, so the entry's job is skipped, and a skip passes.

Writes ``tested=<JSON list of check names>`` to ``$GITHUB_OUTPUT`` and stdout. The list is empty
on any other event, for an entry that groups more than one pull request, for a pull request head
behind the dev head, and whenever an answer from the API is missing or unexpected: every job then
runs as before.
"""

from __future__ import annotations

import json
import os
import subprocess
from collections.abc import Callable

Api = Callable[[str], object]


def passed_on_this_tree(api: Api, repo: str, base_sha: str, head_sha: str) -> list[str]:
    """The checks that passed on the pull request head whose tree the queue entry ``head_sha`` has."""
    entry = api(f"repos/{repo}/git/commits/{head_sha}")
    parents = [parent["sha"] for parent in entry["parents"]]
    if len(parents) != 2 or parents[0] != base_sha:
        return []
    pr_head = parents[1]
    if api(f"repos/{repo}/git/commits/{pr_head}")["tree"]["sha"] != entry["tree"]["sha"]:
        return []
    # The pull request's run merged the dev head of its time into the pull request head. That merge
    # has the head's tree only when the head contains that dev commit, which holds when it contains
    # today's: dev only moves forward.
    if api(f"repos/{repo}/compare/{base_sha}...{pr_head}")["behind_by"] != 0:
        return []
    # Every page: a head that was run again, or by hand, has more than 100 check runs.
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
    done = subprocess.run(["gh", "api", path], check=True, capture_output=True, text=True, timeout=30)
    return json.loads(done.stdout)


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
