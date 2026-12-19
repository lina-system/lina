"""Report weekly merge queue CI duration. Run with python3 -m scripts.ci.queue_trend."""

from __future__ import annotations

import os
from collections.abc import Sequence
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Literal, NamedTuple

from ruamel.yaml import YAML

from scripts.ci.flaky_checks import milestone_number
from scripts.ci.nightly_issue import Api, _gh, _paged

TITLE = "CI: merge queue over its time budget"
MIN_RUNS = 20


class Budget(NamedTuple):
    """Elapsed time limits in seconds."""

    p50: int
    p90: int


def budget() -> Budget:
    path = Path(__file__).resolve().parents[2] / ".github/ci-stages.yml"
    minutes = YAML(typ="safe").load(path)["merge_group_percentiles"]
    return Budget(minutes["p50"] * 60, minutes["p90"] * 60)


def percentiles(seconds: Sequence[int]) -> tuple[int, int]:
    """Nearest rank, using one-based ranks rounded up."""
    ordered = sorted(seconds)
    n = len(ordered)
    return ordered[(n - 1) // 2], ordered[(9 * n - 1) // 10]


def decide(seconds: Sequence[int], limits: Budget, opened: bool) -> Literal["open", "comment", "close", "nothing"]:
    if len(seconds) < MIN_RUNS:
        return "nothing"
    p50, p90 = percentiles(seconds)
    if p50 > limits.p50 or p90 > limits.p90:
        return "comment" if opened else "open"
    return "close" if opened else "nothing"


def timestamp(instant: datetime) -> str:
    return instant.strftime("%Y-%m-%dT%H:%M:%SZ")


def runs_between(api: Api, repo: str, window: tuple[datetime, datetime]) -> list[tuple[int, str]]:
    """Split inclusive ranges before the Actions search limit can truncate a busy week."""
    start, end = window
    path = (f"repos/{repo}/actions/workflows/ci.yml/runs?event=merge_group&status=completed"
            f"&created={timestamp(start)}..{timestamp(end)}&per_page=100")
    first = api(f"{path}&page=1")
    count = first["total_count"]
    if count >= 1000:
        if start == end:
            raise RuntimeError(f"Too many CI runs created at {start}")
        mid = start + timedelta(seconds=int((end - start).total_seconds()) // 2)
        return (runs_between(api, repo, (start, mid))
                + runs_between(api, repo, (mid + timedelta(seconds=1), end)))
    runs = first["workflow_runs"]
    for page in range(2, (count + 99) // 100 + 1):
        runs.extend(api(f"{path}&page={page}")["workflow_runs"])
    if len({run["id"] for run in runs}) != count:
        raise RuntimeError(f"CI run list changed while reading {start} to {end}")
    return [(int((datetime.fromisoformat(run["updated_at"]) - datetime.fromisoformat(run["created_at"])).total_seconds()),
             run["html_url"]) for run in runs if run["conclusion"] != "cancelled"]


def open_issue(api: Api, repo: str, text: str) -> None:
    if not any(label["name"].casefold() == "upkeep" for label in _paged(api, f"repos/{repo}/labels")):
        api(f"repos/{repo}/labels", method="POST", body={"name": "Upkeep", "color": "ededed"})
    body = {"title": TITLE, "labels": ["Upkeep", "maintenance", "ci", "size/S"],
            "body": (f"## Summary\n{text}\n\n## Done when\n"
                     "- [ ] Both percentiles are within budget on a later check with enough runs.\n\n"
                     "## Context\nDepends on: none.\n\nSize: S")}
    if (number := milestone_number(api, repo)) is not None:
        body["milestone"] = number
    api(f"repos/{repo}/issues", method="POST", body=body)


def report(api: Api, repo: str, now: datetime, limits: Budget) -> str:
    start = now - timedelta(days=7)
    runs = runs_between(api, repo, (start, now))
    summary = f"Merge queue CI, {timestamp(start)} to {timestamp(now)}, n={len(runs)}"
    if len(runs) < MIN_RUNS:
        return f"{summary}. Need {MIN_RUNS} runs to evaluate the budget."

    seconds = [duration for duration, _ in runs]
    p50, p90 = percentiles(seconds)
    summary += f", p50={p50}s (limit {limits.p50}s), p90={p90}s (limit {limits.p90}s)"
    issues = _paged(api, f"repos/{repo}/issues?state=open&creator=github-actions%5Bbot%5D")
    issue = next((i for i in issues if i["title"] == TITLE and "pull_request" not in i), None)
    action = decide(seconds, limits, issue is not None)
    slowest = "".join(f"\n- [{duration}s]({url})" for duration, url in sorted(runs, reverse=True)[:5])
    text = f"{summary}.\n\nFive slowest runs\n{slowest}"
    if action == "open":
        open_issue(api, repo, text)
    elif issue is not None:
        path = f"repos/{repo}/issues/{issue['number']}"
        if action == "close":
            text = "Back within budget.\n\n" + text
        api(f"{path}/comments", method="POST", body={"body": text})
        if action == "close":
            api(path, method="PATCH", body={"state": "closed", "state_reason": "completed"})
    return f"{summary}. Issue action: {action}."


if __name__ == "__main__":
    now = datetime.now(timezone.utc).replace(microsecond=0)
    line = report(_gh, os.environ["GITHUB_REPOSITORY"], now, budget())
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary_file:
        print(line, file=summary_file)
