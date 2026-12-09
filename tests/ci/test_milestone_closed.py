"""scripts/release/milestone_closed.py: a tag alpha.N waits for milestone MN to have no open issue."""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts" / "release"))

from milestone_closed import problem

MILESTONES = [
    {"title": "M1 One engine (alpha.1)", "open_issues": 0},
    {"title": "M2 Conversation (alpha.2)", "open_issues": 3},
    {"title": "M12 Later (alpha.12)", "open_issues": 0},
]


def test_alpha_n_passes_only_when_its_milestone_has_no_open_issue() -> None:
    assert problem("0.0.1-alpha.1", MILESTONES) is None
    assert "3 open issues" in problem("0.0.1-alpha.2", MILESTONES)


def test_the_title_matches_by_its_number_and_a_space_not_a_prefix_of_another_number() -> None:
    assert problem("0.0.1-alpha.12", MILESTONES) is None
    assert "0 milestones" in problem("0.0.1-alpha.3", MILESTONES)
    # M1 must not match "M12 Later (alpha.12)", nor M12 match "M1 One engine (alpha.1)".
    assert problem("0.0.1-alpha.1", [{"title": "M12 Later (alpha.12)", "open_issues": 0}]) is not None


def test_releases_that_close_no_milestone_pass() -> None:
    for version in ("0.0.1-alpha.2.1", "0.0.1-alpha.1+dev.3.abc", "0.0.1-alpha.2+dev"):
        assert problem(version, MILESTONES) is None
