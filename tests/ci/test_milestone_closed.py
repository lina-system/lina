"""scripts/release/milestone_closed.py: which release tags docs/development/versioning.md allows."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release" / "milestone_closed.py"
sys.path.insert(0, str(SCRIPT.parent))

from milestone_closed import problem


def milestone(title: str, open_issues: int = 0, state: str = "closed") -> dict:
    return {"title": title, "open_issues": open_issues, "state": state}


def notes(*rows: str) -> str:
    table = "\n".join(f"| {row} |" for row in rows)
    return f"# LINA 0.0.3\n\n## Milestones\n\n| Milestone | State |\n| --- | --- |\n{table}\n\n## Install\n\n| M9 | Done: x |\n"


DONE = notes("M2 Conversation | Done: closed before", "M3 Work that finishes | Done: exit check run 1",
             "M3.5 Owed before Memory | Done: run 2", "M3.6 Domain boundaries | Done: run 3")
ON_DEV = {"dev"}


def m3(**changed: dict) -> list[dict]:
    """The milestones as they will stand when M3 ships: M2, M3, M3.5 and M3.6 closed, M4 and later open."""
    found = {
        "2": milestone("M2 Conversation"),
        "3": milestone("M3 Work that finishes"),
        "3.5": milestone("M3.5 Owed before Memory"),
        "3.6": milestone("M3.6 Domain boundaries"),
    }
    found.update({stage.replace("_", "."): m for stage, m in changed.items()})
    return [milestone("M1 One engine (alpha.1)"), *found.values(), milestone("M4 Memory", 80, "open"),
            milestone("M5 Always on (alpha.5)", 85, "open"), milestone("Upkeep (rolling)", 30, "open")]


def test_0_0_3_is_released_when_m3_and_every_m3_x_are_closed_with_their_evidence() -> None:
    assert problem("0.0.3", m3(), DONE, ON_DEV) is None


def test_0_0_3_is_refused_while_m3_6_is_open() -> None:
    open_m36 = m3(**{"3_6": milestone("M3.6 Domain boundaries", 31, "open")})
    assert "'M3.6 Domain boundaries', which still has 31 open issues" in problem("0.0.3", open_m36, DONE, ON_DEV)
    emptied = m3(**{"3_6": milestone("M3.6 Domain boundaries", 0, "open")})
    assert "'M3.6 Domain boundaries', which is not closed" in problem("0.0.3", emptied, DONE, ON_DEV)


def test_a_milestone_is_found_by_its_stage_never_by_a_longer_one() -> None:
    assert "0 milestones have a title starting 'M3 '" in problem(
        "0.0.3", [m for m in m3() if not m["title"].startswith("M3 ")], DONE, ON_DEV)
    # M3.5 and M3.6 belong to M3; M30 or M4.1 do not.
    later = [*m3(), milestone("M30 Far", 4, "open"), milestone("M4.1 After memory", 2, "open")]
    assert problem("0.0.3", later, DONE, ON_DEV) is None


def test_0_0_n_needs_a_done_row_for_mn_and_each_mn_x_in_the_notes() -> None:
    assert "no row for M3 whose" in problem("0.0.3", m3(), None, ON_DEV)
    open_row = DONE.replace("| Done: run 3", "| Open: running")
    assert "no row for M3.6 whose" in problem("0.0.3", m3(), open_row, ON_DEV)
    bare = DONE.replace("| Done: run 2", "| Done:")
    assert "no row for M3.5 whose" in problem("0.0.3", m3(), bare, ON_DEV)
    # A row outside the Milestones table is no evidence.
    elsewhere = DONE.replace("M3.6 Domain boundaries | Done: run 3", "Boundaries | Done: run 3") + "\n| M3.6 | Done: x |\n"
    assert "no row for M3.6 whose" in problem("0.0.3", m3(), elsewhere, ON_DEV)


def test_another_milestone_the_notes_name_must_be_closed_too() -> None:
    reopened_m2 = m3(**{"2": milestone("M2 Conversation", 1, "open")})
    assert "'M2 Conversation', which still has 1 open issues" in problem("0.0.3", reopened_m2, DONE, ON_DEV)


def test_an_alpha_release_is_a_commit_of_the_trunk_by_either_name() -> None:
    for branches in ({"main"}, {"dev"}, {"main", "feat/1-x"}):
        assert problem("0.0.3", m3(), DONE, branches) is None
    for branches in (set(), {"release/0.0"}, {"feat/1-x"}, {"maint"}):
        assert "not on main" in problem("0.0.3", m3(), DONE, branches)


def test_0_0_4_closes_m4_and_its_m4_x() -> None:
    m4_done = [milestone("M4 Memory") if m["title"] == "M4 Memory" else m for m in m3()]
    m4_done.append(milestone("M4.5 Later memory"))
    four = notes("M4 Memory | Done: run 7", "M4.5 Later memory | Done: run 8")
    assert problem("0.0.4", m4_done, four, ON_DEV) is None
    assert "no row for M4.5 whose" in problem("0.0.4", m4_done, notes("M4 Memory | Done: run 7"), ON_DEV)
    assert "which still has 80 open issues" in problem("0.0.4", m3(), four, ON_DEV)


def test_candidates_nightlies_development_builds_and_fix_releases_are_never_tagged() -> None:
    for version in ("0.0.4-rc.1", "0.0.4-nightly.20261220", "0.0.4-dev.5+abc", "0.0.4-dev.5", "0.0.3+dev",
                    "0.0.3.1", "0.0.3-1", "0.0.1-alpha.5", "0.0.1-alpha.1.2", "0.1.0", "0.3.1", "1.0.0", "v0.0.3",
                    "0.0.03"):
        assert "is not an alpha release" in problem(version, m3(), DONE, ON_DEV), version


def test_0_0_1_and_0_0_2_are_never_released() -> None:
    for version in ("0.0.1", "0.0.2"):
        assert "the first alpha release of this scheme is 0.0.3" in problem(version, m3(), DONE, ON_DEV)


def test_a_bad_milestone_read_fails() -> None:
    for bad in ({"message": "Not Found"}, [{"title": "M3 Work"}], "x", [{"title": "M3 Work", "open_issues": 0}]):
        assert "not a list of milestones" in problem("0.0.3", bad, DONE, ON_DEV)


def run(tmp_path: Path, version: str, stdin: str, branches: str = "dev\n") -> subprocess.CompletedProcess:
    (tmp_path / "notes.md").write_text(DONE)
    (tmp_path / "branches.txt").write_text(branches)
    return subprocess.run(
        [sys.executable, str(SCRIPT), version, "--notes", str(tmp_path / "notes.md"), "--branches",
         str(tmp_path / "branches.txt")],
        input=stdin, capture_output=True, text=True, check=False,
    )


def test_the_command_passes_a_good_release_and_fails_the_rest(tmp_path: Path) -> None:
    assert run(tmp_path, "0.0.3", json.dumps(m3())).returncode == 0
    assert run(tmp_path, "0.0.3", "").returncode == 1
    assert "could not read" in run(tmp_path, "0.0.3", "{not json").stdout
    for version in ("0.0.4-rc.1", "0.0.4-nightly.20261220", "0.0.4-dev.5+abc"):
        failed = run(tmp_path, version, json.dumps(m3()))
        assert failed.returncode == 1 and failed.stdout.startswith("::error::") and "is not an alpha release" in failed.stdout
    assert run(tmp_path, "0.0.3", json.dumps(m3()), branches="feat/1-x\n").returncode == 1
