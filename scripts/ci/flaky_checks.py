"""Record CI checks that failed and then passed on the same tree, and open an Upkeep issue for a repeat offender.

Usage: flaky_checks.py <run id>   (GH_TOKEN, REPO; the Flaky checks workflow runs it after each CI run)

A passed CI run is compared with the earlier attempts of the same run and, for a merge-queue or push run, with the
failed or cancelled merge-queue and push runs of the last LOOKBACK days whose head commit has the same tree. Every job
that failed or hit its time limit there and passed here is flaky: one comment in the ledger issue
(LEDGER_TITLE) names the check, the failed and passed runs and the tests the failed log names. A test (or a check
without test names) recorded REPEAT times within LOOKBACK days gets one Upkeep issue (lina#2005).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from collections.abc import Callable, Iterable
from datetime import datetime, timedelta, timezone

Api = Callable[..., object]

LEDGER_TITLE = "CI: checks that failed and then passed on the same tree"
UPKEEP_MILESTONE = "Upkeep (rolling)"
LOOKBACK, REPEAT = timedelta(days=7), 2
# Fails only when one of its parts failed or hit its time limit, and that part is recorded itself, or when the parts were
# cancelled with their run, as in an entry the merge queue dropped.
GATES = frozenset({"App (build, test and capture)", "Engine contract", "Engine contract (goal)", "Rust tests (Linux)", "Rust tests (Linux arm64)",
                   "Rust tests (macOS)"})
MARK = re.compile(r"<!-- flaky-check (\{.*?\}) -->")
_TIMESTAMP = re.compile(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ")
_COLOR = re.compile(r"\x1b\[[\d;]*m")
_TEST_LINES = (
    re.compile(r"^test (\S+) \.\.\. FAILED$"),  # cargo test
    re.compile(r"^FAILED (\S+::\S+)"),  # pytest
    re.compile(r"^\(fail\) (.+?)(?: \[[\d.]+m?s\])?$"),  # bun test
    re.compile(r"^\s*\d+\) \[[\w-]+\] › (.+?)(?:\s+─+)?$"),  # Playwright's list of failures
    re.compile(r"^not ok \d+ - (.+)$"),  # node --test, TAP reporter
)
# node --test's spec reporter (Node 23 on) lists each failed test under "failing tests:" as `test at <file>:<line>`
# and then `✖ <name> (<duration>)`; its tree above also marks a suite with a failed child that way.
_SPEC_FAILURE = re.compile(r"^\u2716 (.+?) \([\d.]+m?s\)$")
_MAX_TESTS = 20


def failed_tests(log: str) -> list[str]:
    found: dict[str, None] = {}
    previous = ""
    for raw in log.splitlines():
        line = _COLOR.sub("", _TIMESTAMP.sub("", raw)).rstrip()
        after_location, previous = previous.startswith("test at "), line
        if after_location and (match := _SPEC_FAILURE.match(line)):
            found[match.group(1)] = None
            continue
        for pattern in _TEST_LINES:
            if match := pattern.match(line):
                found[match.group(1).strip()] = None
                break
    return list(found)[:_MAX_TESTS]


def flaky_jobs(passed_jobs: Iterable[dict], failed_jobs: Iterable[dict]) -> list[dict]:
    """The failed or cancelled jobs whose check passed afterwards: a failure after the pass is no recovery."""
    green = {job["name"]: job for job in passed_jobs if job.get("conclusion") == "success"}
    return [job for job in failed_jobs
            if job.get("conclusion") in ("failure", "cancelled") and job["name"] in green and job["name"] not in GATES
            and job["completed_at"] <= green[job["name"]]["completed_at"]]


def records(comments: Iterable[dict]) -> list[dict]:
    found = []
    for comment in comments:
        for raw in MARK.findall(comment.get("body") or ""):
            try:
                entry = json.loads(raw)
            except ValueError:
                continue
            if isinstance(entry, dict):
                found.append(entry)
    return found


def subjects(entry: dict) -> list[str]:
    """What a ledger entry counts against: each test, whichever platform's check ran it, or the check when the log
    named none."""
    return list(entry.get("tests") or []) or [entry["check"]]


def repeat_offenders(entries: list[dict], now: datetime) -> dict[str, list[dict]]:
    """Subjects recorded REPEAT or more times within LOOKBACK of ``now``."""
    recent: dict[str, list[dict]] = {}
    for entry in entries:
        if now - datetime.fromisoformat(entry["at"]) <= LOOKBACK:
            for subject in subjects(entry):
                recent.setdefault(subject, []).append(entry)
    return {subject: found for subject, found in recent.items() if len(found) >= REPEAT}


def _quote(text: str) -> str:
    """Inline code a log line cannot break out of, with no mention or link."""
    return "`" + text.replace("`", "'").replace("@", "@​")[:200] + "`"


def record_body(entry: dict, failed_url: str, passed_url: str) -> str:
    tests = "".join(f"\n- {_quote(test)}" for test in entry["tests"]) or "\n- (the log names no test)"
    return (f"<!-- flaky-check {json.dumps(entry, sort_keys=True)} -->\n"
            f"**{_quote(entry['check'])}** failed in [run {entry['failed_run']}]({failed_url}) and passed in "
            f"[run {entry['passed_run']}]({passed_url}) on tree {_quote(entry['tree'][:12])}.{tests}")


def issue_body(subject: str, found: list[dict], ledger_url: str) -> str:
    runs = "".join(f"\n- {entry['at']}: {_quote(entry['check'])} failed in run {entry['failed_run']} and passed in run "
                   f"{entry['passed_run']}"
                   for entry in found)
    return (f"## Summary\n{_quote(subject)} failed and then passed on the same tree {len(found)} times within "
            f"{LOOKBACK.days} days ([ledger]({ledger_url})).{runs}\n\n"
            "## Done when\n- [ ] The cause is named and fixed, and the check passes repeatedly on one tree.\n\n"
            "## Context\nDepends on: none. Opened by the Flaky checks workflow (lina#2005).\n\nSize: S")


def _paged(api: Api, path: str, key: str | None = None, limit: int | None = None) -> list[dict]:
    items: list[dict] = []
    page = 1
    while limit is None or len(items) < limit:
        answer = api(f"{path}{'&' if '?' in path else '?'}per_page=100&page={page}")
        batch = answer[key] if key else answer
        items += batch
        if len(batch) < 100:
            break
        page += 1
    return items


def _issues(api: Api, repo: str, title: str, state: str) -> list[dict]:
    return [issue for issue in _paged(api, f"repos/{repo}/issues?state={state}&creator=github-actions%5Bbot%5D"
                                           "&sort=created&direction=asc")
            if issue["title"] == title and "pull_request" not in issue]


def _open_once(api: Api, repo: str, body: dict, state: str) -> tuple[dict, bool]:
    """The oldest bot issue titled ``body["title"]`` in ``state``, opened when there is none, and whether this call
    opened it. Recorders of two trees can both find none and both open one; each then keeps the oldest and closes its
    own, so one issue remains. GitHub lists a new issue only seconds after creating it, so ``mine`` counts even when
    the list omits it."""
    if found := _issues(api, repo, body["title"], state):
        return found[0], False
    mine = api(f"repos/{repo}/issues", method="POST", body=body)
    oldest = min([*_issues(api, repo, body["title"], state), mine], key=lambda issue: issue["number"])
    if oldest["number"] != mine["number"]:
        api(f"repos/{repo}/issues/{mine['number']}", method="PATCH", body={"state": "closed", "state_reason": "not_planned"})
    return oldest, oldest["number"] == mine["number"]


def ledger(api: Api, repo: str) -> dict:
    body = ("Checks that failed and then passed on the same tree, one comment each, written by the Flaky checks "
            f"workflow (lina#2005). A test recorded {REPEAT} times within {LOOKBACK.days} days gets an Upkeep issue.")
    return _open_once(api, repo, {"title": LEDGER_TITLE, "body": body}, "open")[0]


def of_candidate(run: dict) -> bool:
    """Whether the core asked for the run to check a Forge merge candidate, which must create no issue (lina#1139)."""
    return (run["head_branch"] or "").startswith("lina-checks-")


def failed_counterparts(api: Api, repo: str, run: dict, attempts: list[list[dict]]) -> list[tuple[dict, list[dict]]]:
    found = [({**run, "run_attempt": attempt}, jobs) for attempt, jobs in enumerate(attempts[:-1], 1)]
    since = (datetime.fromisoformat(run["created_at"].replace("Z", "+00:00")) - LOOKBACK).date().isoformat()
    # A cancelled run (a pull request's newer push cancels its CI) can hold a job that failed before the cancel.
    others = [other for status in ("failure", "cancelled")
              for other in _paged(api, f"repos/{repo}/actions/workflows/{run['workflow_id']}/runs?status={status}"
                                       f"&created=%3E%3D{since}", "workflow_runs", limit=500)]
    # A pull request's run tests a merge with the base its API record does not name: its head tree is not what ran.
    # Such a run is compared only with its own attempts, which test the same merge.
    if run["event"] == "pull_request":
        return found
    for other in others:
        if (other["id"] != run["id"] and other["event"] != "pull_request" and not of_candidate(other)
                and other["head_commit"]["tree_id"] == run["head_commit"]["tree_id"]):
            # A failed or cancelled run is never recorded itself, so each of its attempts is read here.
            for attempt in range(1, int(other["run_attempt"]) + 1):
                jobs = _paged(api, f"repos/{repo}/actions/runs/{other['id']}/attempts/{attempt}/jobs", "jobs")
                found.append(({**other, "run_attempt": attempt}, jobs))
    return found


def timed_out(api: Api, repo: str, job: dict) -> bool:
    """Whether a cancelled job hit its ``timeout-minutes``. GitHub concludes it like a job cancelled with its run; only
    the annotation on the job names the reason."""
    return any("exceeded the maximum execution time" in (annotation["message"] or "")
               for annotation in _paged(api, f"repos/{repo}/check-runs/{job['id']}/annotations"))


def milestone_number(api: Api, repo: str) -> int | None:
    for milestone in _paged(api, f"repos/{repo}/milestones?state=open"):
        if milestone["title"] == UPKEEP_MILESTONE:
            return milestone["number"]
    return None


def record(api: Api, log: Callable[[int], str], repo: str, run_id: int, now: datetime) -> list[str]:
    run = api(f"repos/{repo}/actions/runs/{run_id}")
    if run.get("conclusion") != "success" or of_candidate(run):
        return []
    attempts = [_paged(api, f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs", "jobs")
                for attempt in range(1, int(run["run_attempt"]) + 1)]
    # A rerun of failed jobs lists only those jobs, so a check's result is its latest one across the attempts.
    passed = list({job["name"]: job for jobs in attempts for job in jobs}.values())
    pairs = [(failed_run, job) for failed_run, jobs in failed_counterparts(api, repo, run, attempts)
             for job in flaky_jobs(passed, jobs) if job["conclusion"] == "failure" or timed_out(api, repo, job)]
    if not pairs:
        return []
    issue = ledger(api, repo)
    seen = {entry["job"] for entry in records(_paged(api, f"repos/{repo}/issues/{issue['number']}/comments"))}
    wrote = []
    for failed_run, job in pairs:
        if job["id"] in seen:
            continue
        entry = {"check": job["name"], "job": job["id"], "failed_run": failed_run["id"], "passed_run": run["id"],
                 "attempt": failed_run["run_attempt"], "tree": run["head_commit"]["tree_id"],
                 "at": job.get("completed_at") or now.isoformat(), "tests": failed_tests(log(job["id"]))}
        entry["at"] = datetime.fromisoformat(entry["at"].replace("Z", "+00:00")).isoformat()
        seen.add(job["id"])
        api(f"repos/{repo}/issues/{issue['number']}/comments", method="POST",
            body={"body": record_body(entry, failed_run["html_url"], run["html_url"])})
        wrote.append(f"ledger: {job['name']} (job {job['id']}, tests {entry['tests']})")
    # Counted only after this run's records are in the ledger: of two recorders that write the same test at once, the
    # one that reads last sees both records. Records an earlier attempt of this recorder wrote count too, so a rerun
    # opens an issue that attempt failed to open.
    entries = records(_paged(api, f"repos/{repo}/issues/{issue['number']}/comments"))
    jobs = {job["id"] for _, job in pairs}
    mine = {subject for entry in entries if entry["job"] in jobs for subject in subjects(entry)}
    for subject, found in repeat_offenders(entries, now).items():
        if subject not in mine:
            continue
        body = {"title": f"ci: flaky {subject}"[:250], "body": issue_body(subject, found, issue["html_url"]),
                "labels": ["maintenance", "ci", "size/S"]}
        if (number := milestone_number(api, repo)) is not None:
            body["milestone"] = number
        upkeep, opened = _open_once(api, repo, body, "all")
        if opened:
            wrote.append(f"issue #{upkeep['number']} for {subject}")
    return wrote


def _gh(path: str, method: str = "GET", body: dict | None = None) -> object:
    command = ["gh", "api", "--method", method, path]
    if body is not None:
        command += ["--input", "-"]
    out = subprocess.run(command, input=json.dumps(body) if body is not None else None, check=True,
                         capture_output=True, text=True, timeout=60).stdout
    return json.loads(out) if out.strip() else None


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def _job_log(repo: str) -> Callable[[int], str]:
    # The API answers with a redirect to signed storage, which must not receive the token. `gh api` refuses a log
    # holding terminal escapes, which test output has. A log that cannot be read fails the run before its job is
    # recorded, so a rerun of the workflow reads it again instead of keeping a record without test names.
    def fetch(job_id: int) -> str:
        request = urllib.request.Request(f"https://api.github.com/repos/{repo}/actions/jobs/{job_id}/logs", headers={
            "Authorization": f"Bearer {os.environ['GH_TOKEN']}", "Accept": "application/vnd.github+json"})
        try:
            urllib.request.build_opener(_NoRedirect).open(request, timeout=60)
        except urllib.error.HTTPError as answer:
            if answer.code not in (301, 302, 303, 307, 308):
                raise
            location = answer.headers["Location"]
        else:
            raise RuntimeError(f"the log of job {job_id} answered without a redirect to its storage")
        with urllib.request.urlopen(location, timeout=120) as body:
            return body.read().decode("utf-8", "replace")
    return fetch


def main() -> int:
    repo = os.environ["REPO"]
    for line in record(_gh, _job_log(repo), repo, int(sys.argv[1]), datetime.now(timezone.utc)):
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
