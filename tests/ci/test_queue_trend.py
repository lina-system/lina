"""Weekly merge queue duration and incident lifecycle."""

from datetime import datetime, timedelta, timezone
from urllib.parse import parse_qs

import pytest

from scripts.ci.queue_trend import Budget, budget, decide, percentiles, report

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
            assert params["event"] == ["merge_group"] and params["status"] == ["completed"]
            lo, hi = map(datetime.fromisoformat, params["created"][0].split(".."))
            assert start <= lo <= hi <= NOW
            batch = runs if lo <= start <= hi else []
            offset = (int(params["page"][0]) - 1) * 100
            return {"workflow_runs": batch[offset:offset + 100], "total_count": len(batch)}
        if route.endswith("/milestones"):
            return [{"title": "Upkeep (rolling)", "number": 8}]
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
