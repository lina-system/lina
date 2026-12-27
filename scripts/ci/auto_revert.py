"""Decide whether a failed CI run of the trunk warrants a revert pull request."""

from collections.abc import Iterable
from dataclasses import dataclass
from typing import TypedDict


class Run(TypedDict):
    id: int
    path: str
    name: str
    event: str
    head_branch: str
    head_sha: str
    run_number: int
    run_attempt: int
    conclusion: str | None
    html_url: str


@dataclass(frozen=True, slots=True)
class Merge:
    tip: str
    parents: tuple[str, ...]
    pulls: tuple[int, ...]
    paths: tuple[str, ...]


MOVED = "Later changes on the trunk may depend on this merge. Check them before reverting."


def blocker(run: Run, history: Iterable[Run] | None, merge: Merge) -> str | None:
    """A fresh per-merge search replaces the previous-run check when history is absent."""
    if merge.tip != run["head_sha"]:
        return MOVED
    if len(merge.parents) != 2:
        return "Ambiguous culprit. Expected one two-parent merge."
    if len(merge.pulls) != 1:
        return "Ambiguous culprit. Expected one merged PR into the trunk."
    if any("migrations" in path.lower().split("/") for path in merge.paths):
        return "Store migrations require manual recovery."
    if any(path.lower().startswith(".github/workflows/") for path in merge.paths):
        return "Review workflow changes manually."
    if not merge.paths:
        return "No change to revert cleanly."
    if history is None:
        return None
    earlier = (item for item in history if item["head_branch"] == run["head_branch"] and item["event"] == run["event"]
               and item["run_number"] < run["run_number"])
    previous = max(earlier, key=lambda item: item["run_number"], default=None)
    if not previous or previous["head_sha"] != merge.parents[0]:
        return "Ambiguous culprit. Several merges or no comparable CI run on the first parent."
    if previous["conclusion"] != "success":
        return "Ambiguous culprit. The previous CI run on the first parent did not pass."
    return None


def reproduction(retry: Run, failed: set[str], repeated: set[str]) -> str | None:
    if retry["run_attempt"] != 2:
        return "Could not isolate the single retry."
    if retry["conclusion"] == "success":
        return "The failure did not reproduce. Likely flaky."
    if retry["conclusion"] != "failure" or not failed or failed != repeated:
        return "The retry did not reproduce the same failed jobs."
    return None
