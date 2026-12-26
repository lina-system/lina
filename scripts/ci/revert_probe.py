"""Compare attempt-specific job failures without running the candidate locally."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPException
from urllib.parse import quote

from scripts.ci.flaky_checks import _job_log
from scripts.ci.nightly_issue import Api
from scripts.ci.revert_search import Unproved

QUICK = {"Quick lint", "Quick app types"}
JOBS = QUICK | {
    "Lint", "CI script tests", "Browser task suite", "Browser service", "LINA Helper (macOS)",
    "App tests (unit)", "App tests (browser-1)", "App tests (browser-2)", "App glasses lens (simulator)",
}
SHA = re.compile(r"[0-9a-f]{40}")


def _positive(value: object) -> bool:
    return type(value) is int and value > 0


def _validate(repo: str, job: str) -> None:
    if job not in JOBS or not re.fullmatch(r"[\w-]+/[\w-][\w.-]*", repo):
        raise Unproved("Unknown repository or CI job.")


def _request(api: Api, path: str, **kwargs) -> dict:
    try:
        response = api(path, **kwargs)
    except (OSError, subprocess.SubprocessError, ValueError, HTTPException):
        raise Unproved("Could not read CI evidence from GitHub.") from None
    if not isinstance(response, dict):
        raise Unproved("Missing GitHub response.")
    return response


def _job(api: Api, repo: str, run_id: int, attempt: int, name: str, *, dispatched: bool = False) -> dict:
    if not _positive(run_id) or not _positive(attempt):
        raise Unproved("Invalid run or attempt.")
    # Both workflows fit on one page. A truncated list cannot establish uniqueness.
    page = _request(api, f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")
    jobs = page.get("jobs")
    if (not isinstance(jobs, list) or page.get("total_count") != len(jobs)
            or not all(isinstance(row, dict) and row.get("name") for row in jobs)):
        raise Unproved("Incomplete job list.")
    matches = [row for row in jobs if row["name"] == name]
    if len(matches) != 1:
        raise Unproved("Missing or ambiguous CI job.")
    row = matches[0]
    if (not _positive(row.get("id")) or row.get("run_id") != run_id or row.get("run_attempt") != attempt
            or row.get("status") != "completed" or row.get("conclusion") not in ("success", "failure")):
        raise Unproved("No definitive job result for this attempt.")
    if dispatched:
        for other in jobs:
            if other is row or other.get("conclusion") == "skipped":
                continue
            if other["name"] != "Probe / Detect affected areas" or other.get("conclusion") != "success":
                raise Unproved("The probe did not isolate the selected job.")
    return row


def _log(repo: str, row: dict) -> str:
    try:
        raw = _job_log(repo)(row["id"])
    except (OSError, RuntimeError, HTTPException, ValueError, KeyError):
        raise Unproved("Could not read the CI job log.") from None
    clean = re.sub(r"\x1b\[[0-9;]*m", "", raw.replace("\r\n", "\n"))
    return re.sub(r"(?m)^\ufeff?\d{4}-\d\d-\d\dT[\d:.]+Z ", "", clean)


def _fingerprint(job: str, row: dict, log: str) -> str:
    steps = row.get("steps")
    if not isinstance(steps, list) or not all(isinstance(step, dict) for step in steps):
        raise Unproved("Missing CI steps.")
    failed = [s.get("name") for s in steps if s.get("conclusion") == "failure"]
    if len(failed) != 1 or not isinstance(failed[0], str):
        raise Unproved("Expected one failed step.")
    step = failed[0]
    if re.search(r"(?i)no space left on device|out of memory|signal: 9|connection reset|"
                 r"operation was canceled|runner lost communication|process completed with exit code 137", log):
        raise Unproved("Possible runner failure.")

    # Preserve test paths, browser projects and diagnostic locations. Ignore
    # reporter ordinals and timing. A step name alone cannot identify a bug.
    evidence = []
    if job == "CI script tests" and step == "Run tests/ci":
        evidence = re.findall(r"(?m)^FAILED (tests/ci/\S+\.py::[^\n]+)$", log)
        if len(re.findall(r"(?m)^(?:FAILED|ERROR) ", log)) != 1:
            raise Unproved("Incomplete or multiple pytest failures.")
    elif job.startswith("App tests (browser-") and step.startswith("Capture "):
        evidence = re.findall(r"(?m)^ *\d+\) (\[[^\n]+?\] › \S+:\d+:\d+ › .+?)(?: +─+)? *$", log)
        if len(re.findall(r"(?m)^ *\d+\) \[", log)) != 1:
            raise Unproved("Incomplete or multiple Playwright failures.")
    elif (job, step) in {("Lint", "ruff check ."), ("Quick lint", "Run pinned Ruff")}:
        evidence = re.findall(r"(?m)^([A-Z]+\d+ .+)\n *--> (.+\.pyi?:\d+:\d+)$", log)
        evidence += re.findall(r"(?m)^(.+\.pyi?:\d+:\d+): ([A-Z]+\d+ .+)$", log)
        if re.search(r"(?m)^Found (?!1 error\.)\d+ errors?", log):
            raise Unproved("Multiple Ruff diagnostics.")
    elif step in {"Run npm run typecheck", "Type check", "Build", "Build the glasses client"}:
        evidence = re.findall(r"(?m)^(.+\.[jt]sx?\(\d+,\d+\): error TS\d+: .+)$", log)
        if log.count("error TS") != 1:
            raise Unproved("Incomplete or multiple TypeScript diagnostics.")
    elif (job, step) == ("App tests (unit)", "Test"):
        # Vitest names each failed test or file once on a FAIL line.
        evidence = re.findall(r"(?m)^ FAIL  (.+?) *$", log)
    elif step in {"Design evaluation tests", "Service tests", "Self-tests", "Test"}:
        evidence = re.findall(r"(?m)^test at (.+:\d+)\n✖ (.+) \([\d.]+m?s\)$", log)
    if len(evidence) != 1:
        raise Unproved("Expected one concrete test or diagnostic failure.")
    identity = json.dumps([job, step, evidence[0]])
    return hashlib.sha256(identity.encode()).hexdigest()


def signature(api: Api, repo: str, run_id: int, attempt: int, job: str) -> str:
    """Return an opaque failure identity, or the empty string for a successful job."""
    _validate(repo, job)
    row = _job(api, repo, run_id, attempt, job)
    return "" if row["conclusion"] == "success" else _fingerprint(job, row, _log(repo, row))


def probe(api: Api, repo: str, branch: str, sha: str, job: str) -> str:
    """Dispatch the default branch's workflow and verify its checkout before scoring."""
    _validate(repo, job)
    root = f"repos/{repo}"
    if not SHA.fullmatch(sha) or not branch or _request(api, root).get("default_branch") != branch:
        raise Unproved("Expected a full target SHA and the default branch.")
    ref = _request(api, f"{root}/git/ref/heads/{quote(branch, safe='/')}").get("object")
    if (not isinstance(ref, dict) or ref.get("type") != "commit"
            or not isinstance(ref.get("sha"), str) or not SHA.fullmatch(ref["sha"])):
        raise Unproved("Missing default branch commit.")
    head = ref["sha"]
    response = _request(api, f"{root}/actions/workflows/revert-probe.yml/dispatches", method="POST", body={
        "ref": branch, "inputs": {"target": sha, "probe_job": job}, "return_run_details": True,
    })
    run_id = response.get("workflow_run_id")
    if not _positive(run_id):
        raise Unproved("Dispatch did not identify a run.")

    deadline = time.monotonic() + 30 * 60
    while time.monotonic() < deadline:
        run = _request(api, f"{root}/actions/runs/{run_id}")
        if (run.get("id") != run_id or run.get("run_attempt") != 1
                or run.get("event") != "workflow_dispatch" or run.get("path") != ".github/workflows/revert-probe.yml"
                or run.get("head_branch") != branch or run.get("head_sha") != head):
            raise Unproved("Dispatch changed workflow, commit or attempt.")
        if run.get("status") == "completed":
            name = f"Quick proof / {job}" if job in QUICK else f"Probe / {job}"
            row = _job(api, repo, run_id, 1, name, dispatched=True)
            if row.get("head_sha") != head or row["conclusion"] != run.get("conclusion"):
                raise Unproved("Job does not match the dispatched run.")
            # The run's head identifies the workflow. Only checkout reports the
            # candidate actually tested, including on a successful probe.
            log = _log(repo, row)
            commits = re.findall(
                r"(?m)^(?:##)?\[command\](?:\S+/)?git log -1 --format=%H\n([a-f0-9]{40})$", log
            )
            if commits != [sha]:
                raise Unproved("Cannot verify the checkout of the requested target.")
            return "" if row["conclusion"] == "success" else _fingerprint(job, row, log)
        if run.get("status") not in ("queued", "in_progress", "waiting", "pending", "requested"):
            raise Unproved("Unknown dispatch status.")
        time.sleep(15)
    raise Unproved("CI probe exceeded 30 minutes.")


def probe_all(api: Api, repo: str, branch: str, shas: list[str], job: str) -> list[str]:
    """Independent probes run at once, so a round takes no longer than its slowest one."""
    with ThreadPoolExecutor(max_workers=8) as pool:
        return list(pool.map(lambda sha: probe(api, repo, branch, sha, job), shas))
