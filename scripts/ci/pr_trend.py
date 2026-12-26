"""Report weekly pull request CI and revert recovery. Run with python3 -m scripts.ci.pr_trend."""

from __future__ import annotations

import os
import re
from collections import Counter
from collections.abc import Sequence
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Literal, NamedTuple
from urllib.parse import urlencode

from ruamel.yaml import YAML

from scripts.ci.flaky_checks import milestone_number
from scripts.ci.nightly_issue import Api, _gh, _paged

TITLE = "CI: pull requests over their time budget"
MIN_RUNS = 20
# Each run costs a request, and the hourly limit is shared with the merge gates.
JOB_SAMPLE = 100
JOB_LIMIT = 15 * 60
FAILED = ("failure", "timed_out", "startup_failure")


class Budget(NamedTuple):
    """Elapsed time limits in seconds."""

    p50: int
    p90: int


def budget() -> Budget:
    path = Path(__file__).resolve().parents[2] / ".github/ci-stages.yml"
    minutes = YAML(typ="safe").load(path)["pull_request_percentiles"]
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


def runs_between(api: Api, repo: str, window: tuple[datetime, datetime]) -> list[dict]:
    """Split inclusive ranges before the Actions search limit can truncate a busy week."""
    start, end = window
    path = (f"repos/{repo}/actions/workflows/ci.yml/runs?event=pull_request&status=completed"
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
    return [run for run in runs if run["conclusion"] != "cancelled"]


def elapsed(start: str, end: str) -> int:
    return int((datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds())


def job_summary(api: Api, repo: str, runs: list[dict]) -> str:
    size = min(len(runs), JOB_SAMPLE)
    waits, durations = [], []
    for run in (runs[i * len(runs) // size] for i in range(size)):
        path = f"repos/{repo}/actions/runs/{run['id']}/jobs?filter=all"
        for job in _paged(api, path, "jobs"):
            if job["conclusion"] == "skipped" or not job.get("started_at"):
                continue
            if job.get("created_at"):
                waits.append(elapsed(job["created_at"], job["started_at"]))
            if job.get("completed_at"):
                durations.append((elapsed(job["started_at"], job["completed_at"]), job["name"], job["html_url"]))
    longest = "unknown"
    if durations:
        seconds, name, url = max(durations)
        longest = f"[`{name}`]({url}) {seconds}s"
    wait = "unknown"
    if waits:
        p50, p90 = percentiles(waits)
        wait = f"p50={p50}s, p90={p90}s, max={max(waits)}s"
    over = sum(seconds > JOB_LIMIT for seconds, _, _ in durations)
    return (f"Jobs read from {size} of {len(runs)} runs, spread over the week.\n\n"
            f"Longest job: {longest} ({over}/{len(durations)} over {JOB_LIMIT}s).\n\n"
            f"Runner wait (job creation to start, n={len(waits)}): {wait}.")


def recovery(api: Api, repo: str, trunk: str, pull: dict) -> str:
    """Only the two push verdicts on the revert merge itself measure recovery."""
    sha = pull.get("merge_commit_sha")
    if not sha:
        return "unknown"
    query = urlencode({"event": "push", "branch": trunk, "head_sha": sha})
    results = []
    for workflow in ("quick", "ci"):
        path = f"repos/{repo}/actions/workflows/{workflow}.yml/runs?{query}"
        runs = _paged(api, path, "workflow_runs")
        matches = [run for run in runs if run["head_sha"] == sha and run["head_branch"] == trunk
                   and run["event"] == "push"
                   and datetime.fromisoformat(run["created_at"]) >= datetime.fromisoformat(pull["merged_at"])]
        if not matches:
            return "unknown"
        latest = max(matches, key=lambda run: (run["created_at"], run["id"]))
        if latest["status"] != "completed" or latest["conclusion"] not in ("success", *FAILED):
            return "unknown"
        results.append(latest["conclusion"])
    return "recovered" if results == ["success", "success"] else "still red"


def revert_summary(api: Api, repo: str, trunk: str, start: datetime, end: datetime) -> str:
    query = urlencode({"base": trunk, "state": "closed", "sort": "updated", "direction": "desc"})
    path = f"repos/{repo}/pulls?{query}&per_page=100"
    outcomes = Counter()
    seen = set()
    page = 1
    while True:
        pulls = api(f"{path}&page={page}")
        for pull in pulls:
            if not pull["merged_at"] or not start <= datetime.fromisoformat(pull["merged_at"]) <= end:
                continue
            if pull["number"] in seen:
                continue
            seen.add(pull["number"])
            if (re.fullmatch(rf"revert/{re.escape(trunk)}-[0-9a-f]{{40}}", pull["head"]["ref"])
                    or re.search(r"<!-- lina-revert:[0-9a-f]{40} -->", pull["body"] or "")):
                outcomes[recovery(api, repo, trunk, pull)] += 1
        # Merging updates a PR, so older pages cannot include another merge in this window.
        if len(pulls) < 100 or datetime.fromisoformat(pulls[-1]["updated_at"]) < start:
            break
        page += 1
    known = outcomes["recovered"] + outcomes["still red"]
    rate = f"{outcomes['recovered']}/{known} recovered" if known else "no decided pairs"
    return (f"Revert recovery (Quick and CI on the merge commit): {rate}, "
            f"{outcomes['still red']} still red, {outcomes['unknown']} unknown.")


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


def report(api: Api, repo: str, now: datetime, limits: Budget, trunk: str = "main") -> str:
    start = now - timedelta(days=7)
    runs = runs_between(api, repo, (start, now))
    summary = f"Pull request CI, {timestamp(start)} to {timestamp(now)}, n={len(runs)}."
    timings = [(elapsed(run["created_at"], run["updated_at"]), run["html_url"]) for run in runs]
    seconds = [duration for duration, _ in timings]
    if seconds:
        p50, p90 = percentiles(seconds)
        summary += f" Elapsed p50={p50}s (limit {limits.p50}s), p90={p90}s (limit {limits.p90}s)."
    failures = sum(run["conclusion"] in FAILED for run in runs)
    summary += (f"\n\nFailed runs: {failures}/{len(runs)}.\n\n{job_summary(api, repo, runs)}"
                f"\n\n{revert_summary(api, repo, trunk, start, now)}")
    if len(runs) < MIN_RUNS:
        return f"{summary}\n\nNeed {MIN_RUNS} runs to evaluate the budget."

    issues = _paged(api, f"repos/{repo}/issues?state=open&creator=github-actions%5Bbot%5D")
    issue = next((i for i in issues if i["title"] == TITLE and "pull_request" not in i), None)
    action = decide(seconds, limits, issue is not None)
    slowest = "".join(f"\n- [{duration}s]({url})" for duration, url in sorted(timings, reverse=True)[:5])
    text = f"{summary}\n\nFive slowest runs\n{slowest}"
    if action == "open":
        open_issue(api, repo, text)
    elif issue is not None:
        path = f"repos/{repo}/issues/{issue['number']}"
        if action == "close":
            text = "Back within budget.\n\n" + text
        api(f"{path}/comments", method="POST", body={"body": text})
        if action == "close":
            api(path, method="PATCH", body={"state": "closed", "state_reason": "completed"})
    return f"{summary}\n\nIssue action: {action}."


if __name__ == "__main__":
    now = datetime.now(timezone.utc).replace(microsecond=0)
    line = report(_gh, os.environ["GITHUB_REPOSITORY"], now, budget(), os.environ["GITHUB_REF_NAME"])
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary_file:
        print(line, file=summary_file)
