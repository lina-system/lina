"""Weekly pull request duration, incident lifecycle and revert recovery."""

from datetime import datetime, timedelta, timezone
from urllib.parse import parse_qs

import pytest

from scripts.ci.pr_trend import Budget, budget, decide, job_summary, percentiles, report, revert_summary

NOW = datetime(2026, 12, 18, 17, 23, tzinfo=timezone.utc)


def test_nearest_rank_uses_the_ordered_sample_and_rounds_rank_up():
    assert percentiles(list(range(21, 0, -1))) == (11, 19)
    assert percentiles(list(range(20, 0, -1))) == (10, 18)


@pytest.mark.parametrize(("seconds", "opened", "expected"), [
    ([], False, "nothing"),
    ([999] * 19, False, "nothing"),
    ([1] * 19, True, "nothing"),
    ([60] * 10 + [120] * 10, False, "nothing"),
    ([60] * 10 + [120] * 10, True, "close"),
    ([61] * 20, False, "open"),
    ([1] * 17 + [121] * 3, True, "comment"),
])
def test_only_a_large_enough_sample_changes_the_issue(seconds, opened, expected):
    assert decide(seconds, Budget(60, 120), opened) == expected


def test_weekly_report_tracks_one_issue_through_recovery():
    issues, comments = [], []
    start = NOW - timedelta(days=7)
    runs = [
        {"id": i, "created_at": start.isoformat(), "updated_at": (start + timedelta(seconds=i)).isoformat(),
         "conclusion": "cancelled" if i <= 81 else "failure", "html_url": f"https://ci/{i}"}
        for i in range(1, 102)
    ]

    def api(path, method="GET", body=None):
        route, _, query = path.partition("?")
        params = parse_qs(query)
        if route.endswith("/actions/workflows/ci.yml/runs"):
            assert params["event"] == ["pull_request"] and params["status"] == ["completed"]
            lo, hi = map(datetime.fromisoformat, params["created"][0].split(".."))
            assert start <= lo <= hi <= NOW
            batch = runs if lo <= start <= hi else []
            offset = (int(params["page"][0]) - 1) * 100
            return {"workflow_runs": batch[offset:offset + 100], "total_count": len(batch)}
        if route.endswith("/jobs"):
            assert runs[int(route.split("/")[-2]) - 1]["conclusion"] != "cancelled"
            return {"jobs": []}
        if route.endswith("/pulls"):
            return []
        if route.endswith("/milestones"):
            return [{"title": "Rolling", "number": 8}]
        if route.endswith("/labels"):
            return [{"name": "Upkeep"}]
        if route.endswith("/issues"):
            if method == "POST":
                issues.append({**body, "number": 42, "state": "open"})
                return issues[-1]
            return [i for i in issues if i["state"] == "open"]
        if route.endswith("/issues/42/comments"):
            comments.append(body["body"])
        elif method == "PATCH" and route.endswith("/issues/42"):
            issues[0].update(body)
        else:
            raise AssertionError(path)

    report(api, "o/r", NOW, Budget(90, 100))
    [issue] = issues
    assert "Upkeep" in issue["labels"] and issue["milestone"] == 8
    assert "n=20" in issue["body"] and "p50=91s" in issue["body"] and "p90=99s" in issue["body"]
    assert "Failed runs: 20/20" in issue["body"]
    assert [link.split(")")[0] for link in issue["body"].split("https://ci/")[1:]] == ["101", "100", "99", "98", "97"]
    report(api, "o/r", NOW, Budget(90, 100))
    assert len(issues) == len(comments) == 1
    runs.pop()
    assert "n=19" in report(api, "o/r", NOW, Budget(100, 200))
    assert issue["state"] == "open" and len(comments) == 1
    runs[0]["conclusion"] = "success"
    report(api, "o/r", NOW, Budget(100, 200))
    assert issue["state"] == "closed" and len(comments) == 2


def test_busy_week_counts_each_second_at_the_split_once():
    def api(path):
        if "/jobs?" in path:
            return {"jobs": []}
        if "/pulls?" in path:
            return []
        params = parse_qs(path.partition("?")[2])
        lo, hi = map(datetime.fromisoformat, params["created"][0].split(".."))
        if hi - lo == timedelta(days=7):
            return {"total_count": 1000}
        mid = NOW - timedelta(days=3, hours=12)
        times = [mid, mid + timedelta(seconds=1)]
        rows = [{"created_at": t.isoformat(), "updated_at": t.isoformat(),
                 "id": i, "html_url": f"https://ci/{i}", "conclusion": "success"}
                for i, t in enumerate(times) if lo <= t <= hi]
        return {"total_count": len(rows), "workflow_runs": rows}

    assert "n=2." in report(api, "o/r", NOW, budget())


def test_small_week_reports_job_times_across_pages_without_touching_issues():
    start = NOW - timedelta(hours=1)

    def job(wait, duration):
        began = start + timedelta(seconds=wait)
        return {"name": "Lint", "html_url": "https://ci/jobs/1", "conclusion": "success",
                "created_at": start.isoformat(), "started_at": began.isoformat(),
                "completed_at": (began + timedelta(seconds=duration)).isoformat()}

    def api(path):
        route, _, query = path.partition("?")
        if route.endswith("/ci.yml/runs"):
            return {"total_count": 1, "workflow_runs": [
                {"id": 2, "created_at": start.isoformat(), "updated_at": NOW.isoformat(),
                 "conclusion": "timed_out", "html_url": "https://ci/2"}]}
        if route.endswith("/runs/2/jobs"):
            params = parse_qs(query)
            assert params["filter"] == ["all"]
            if params["page"] == ["1"]:
                return {"jobs": [job(3, 900)] * 89 + [job(7, 20)] * 11}
            return {"jobs": [job(19, 901), {**job(99, 999), "conclusion": "skipped"},
                             {"conclusion": "cancelled", "started_at": None}]}
        if route.endswith("/pulls"):
            return []
        raise AssertionError(path)

    assert budget() == Budget(900, 1200)
    summary = report(api, "o/r", NOW, budget())
    assert "p50=3600s" in summary and "p90=3600s" in summary
    assert "Failed runs: 1/1" in summary
    assert "[`Lint`](https://ci/jobs/1) 901s (1/101 over 900s)" in summary
    assert "p50=3s, p90=7s, max=19s" in summary


def test_busy_week_reads_the_jobs_of_a_spread_sample():
    read = []

    def api(path):
        read.append(int(path.split("/")[5]))
        return {"jobs": []}

    summary = job_summary(api, "o/r", [{"id": i} for i in range(736)])
    assert len(read) == 100 and read == sorted(set(read))
    assert read[0] < 8 and read[-1] >= 728
    assert "100 of 736 runs" in summary


@pytest.mark.parametrize(("quick", "ci", "expected"), [
    ("success", "success", "1/1 recovered, 0 still red, 0 unknown"),
    ("failure", "success", "0/1 recovered, 1 still red, 0 unknown"),
    ("success", "timed_out", "0/1 recovered, 1 still red, 0 unknown"),
    ("startup_failure", "success", "0/1 recovered, 1 still red, 0 unknown"),
    ("success", "cancelled", "no decided pairs, 0 still red, 1 unknown"),
    ("success", None, "no decided pairs, 0 still red, 1 unknown"),
    ("missing", "success", "no decided pairs, 0 still red, 1 unknown"),
])
def test_recovery_uses_both_push_results_on_the_revert_merge(quick, ci, expected):
    merged = NOW - timedelta(hours=1)
    sha = "b" * 40
    pull = {"number": 12, "head": {"ref": "revert/main-" + "a" * 40}, "body": None,
            "merged_at": merged.isoformat(), "merge_commit_sha": sha}

    def api(path):
        route, _, query = path.partition("?")
        params = parse_qs(query)
        if route.endswith("/pulls"):
            assert params["base"] == ["main"] and params["state"] == ["closed"]
            if params["page"] == ["1"]:
                return [{**pull, "merged_at": None, "updated_at": NOW.isoformat()}] * 100
            return [pull, {**pull, "number": 13, "head": {"ref": "fix"}, "title": "Revert #1"},
                    {**pull, "number": 14, "merged_at": (NOW - timedelta(days=8)).isoformat()}]
        assert params["event"] == ["push"] and params["branch"] == ["main"] and params["head_sha"] == [sha]
        assert route.endswith(("/quick.yml/runs", "/ci.yml/runs"))
        verdict = quick if route.endswith("/quick.yml/runs") else ci
        run = {"id": 9, "head_sha": sha, "head_branch": "main", "event": "push",
               "created_at": NOW.isoformat(), "status": "completed" if verdict else "in_progress",
               "conclusion": verdict}
        if params["page"] == ["1"]:
            return {"workflow_runs": [{**run, "head_sha": "c" * 40, "conclusion": "success"}] * 100}
        if verdict == "missing":
            return {"workflow_runs": [{**run, "created_at": (merged - timedelta(seconds=1)).isoformat(),
                                       "conclusion": "success"}]}
        return {"workflow_runs": [run]}

    assert expected in revert_summary(api, "o/r", "main", NOW - timedelta(days=7), NOW)


def test_explicit_revert_marker_counts_even_without_pr_runs_or_merge_sha():
    def api(path):
        if "/ci.yml/runs?" in path:
            return {"total_count": 0, "workflow_runs": []}
        if "/pulls?" in path:
            return [{"number": 1, "head": {"ref": "repair"}, "body": f"<!-- lina-revert:{'d' * 40} -->",
                     "merged_at": NOW.isoformat(), "merge_commit_sha": None}]
        raise AssertionError(path)

    summary = report(api, "o/r", NOW, budget())
    assert "n=0." in summary and "Longest job: unknown" in summary
    assert "0 still red, 1 unknown" in summary
