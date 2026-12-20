"""scripts/release/milestone_closed.py: which release tags docs/development/versioning.md allows."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release" / "milestone_closed.py"
sys.path.insert(0, str(SCRIPT.parent))

from milestone_closed import problem

ON_TRUNK = {"main"}
TAGS = {"v0.0.1-alpha.1", "v0.0.1-alpha.1.1"}


def milestone(title: str, open_issues: int = 0, state: str = "closed") -> dict:
    return {"title": title, "open_issues": open_issues, "state": state}


def issue(number: int, state: str = "closed", milestone_title: str | None = "0.1.0") -> dict:
    return {"number": number, "state": state, "milestone": milestone_title and {"title": milestone_title}}


def notes(heading: str, *rows: str) -> str:
    table = "\n".join(f"| {row} |" for row in rows)
    return f"# LINA\n\n## {heading}\n\n| What | State |\n| --- | --- |\n{table}\n\n## Install\n\n| #9 | Done: x |\n"


ALPHA_1 = notes("Epics", "#2070 Owed before Memory | Done: exit check run 1")
ALPHA_2 = notes("Epics", "#2071 Domain boundaries | Done: run 2")
EPICS = [issue(2070), issue(2071), issue(2072, "open")]


def test_an_alpha_follows_a_newly_closed_epic_of_0_1_0() -> None:
    assert problem("0.1.0-alpha.1", [], ALPHA_1, ON_TRUNK, TAGS, EPICS) is None
    assert problem("0.1.0-alpha.2", [], ALPHA_2, {"main"}, TAGS | {"v0.1.0-alpha.1"}, EPICS, [ALPHA_1]) is None


def test_an_alpha_is_refused_without_a_new_closed_epic_with_its_evidence() -> None:
    after = TAGS | {"v0.1.0-alpha.1"}
    assert "names no epic" in problem("0.1.0-alpha.1", [], None, ON_TRUNK, TAGS, EPICS)
    assert "names no epic" in problem("0.1.0-alpha.1", [], notes("Milestones", "0.1.0 | Done: x"), ON_TRUNK, TAGS, EPICS)
    open_epic = notes("Epics", "#2072 Memory | Done: run 3")
    assert "#2072, which is not closed" in problem("0.1.0-alpha.2", [], open_epic, ON_TRUNK, after, EPICS, [ALPHA_1])
    assert "an earlier alpha already shipped" in problem("0.1.0-alpha.2", [], ALPHA_1, ON_TRUNK, after, EPICS, [ALPHA_1])
    running = notes("Epics", "#2071 Domain boundaries | Open: running")
    assert "is not 'Done: <evidence>'" in problem("0.1.0-alpha.2", [], running, ON_TRUNK, after, EPICS, [ALPHA_1])
    elsewhere = [issue(2071, milestone_title="0.2.0")]
    assert "not an epic of milestone 0.1.0" in problem("0.1.0-alpha.2", [], ALPHA_2, ON_TRUNK, after, elsewhere, [ALPHA_1])
    assert "#2071, which is not an issue" in problem("0.1.0-alpha.2", [], ALPHA_2, ON_TRUNK, after, [], [ALPHA_1])


def test_an_alpha_follows_the_one_before_on_the_trunk() -> None:
    assert "follows v0.1.0-alpha.1, which is not tagged" in problem("0.1.0-alpha.2", [], ALPHA_2, ON_TRUNK, TAGS, EPICS)
    for branches in (set(), {"release/0.1"}, {"maint"}):
        assert "not on main" in problem("0.1.0-alpha.1", [], ALPHA_1, branches, TAGS, EPICS)


def test_a_release_closes_the_milestone_titled_exactly_with_its_version() -> None:
    zero = notes("Milestones", "0.1.0 | Done: run 9")
    done = [milestone("0.1.0"), milestone("0.2.0", 25, "open"), milestone("Native mobile app (later)", 5, "open")]
    assert problem("0.1.0", done, zero, ON_TRUNK, TAGS) is None
    assert "'0.1.0', which still has 3 open issues" in problem("0.1.0", [milestone("0.1.0", 3, "open")], zero, ON_TRUNK, TAGS)
    assert "'0.1.0', which is not closed" in problem("0.1.0", [milestone("0.1.0", 0, "open")], zero, ON_TRUNK, TAGS)
    assert "no row for 0.1.0 whose" in problem("0.1.0", done, None, ON_TRUNK, TAGS)
    assert "no row for 0.1.0 whose" in problem("0.1.0", done, notes("Milestones", "0.1.0 | Open: x"), ON_TRUNK, TAGS)
    for other in (["0.1.0 Memory"], ["0.1.01", "0.10.0"], ["M5 Always on"]):
        assert "0 milestones are titled '0.1.0'" in problem("0.1.0", [milestone(t) for t in other], zero, ON_TRUNK, TAGS)
    two = notes("Milestones", "0.2.0 | Done: run 11", "0.1.0 | Done: earlier")
    assert "'0.1.0', which still has 1 open issues" in problem(
        "0.2.0", [milestone("0.2.0"), milestone("0.1.0", 1, "open")], two, ON_TRUNK, TAGS)
    assert "not on main" in problem("0.2.0", [milestone("0.2.0")], two, {"release/0.1"}, TAGS)


def test_a_fix_release_follows_the_one_before_on_its_release_branch() -> None:
    fix = notes("Milestones", "0.1.1 | Done: run 13")
    after = TAGS | {"v0.1.0"}
    assert problem("0.1.1", [milestone("0.1.0"), milestone("0.1.1")], fix, {"release/0.1"}, after) is None
    assert "0 milestones are titled '0.1.1'" in problem("0.1.1", [milestone("0.1.0")], fix, {"release/0.1"}, after)
    assert "v0.1.0, which is not tagged" in problem("0.1.1", [milestone("0.1.1")], fix, {"release/0.1"}, TAGS)
    for branches in ({"main"}, {"dev"}, {"release/0.2"}, set()):
        assert "not on release/0.1" in problem("0.1.1", [milestone("0.1.1")], fix, branches, after)


def test_builds_old_alpha_forms_and_1_0_are_never_tagged() -> None:
    for version in ("0.1.0-alpha.0", "0.1.0-alpha.3.dev.4310+abc", "0.1.0-alpha.3.dev", "0.1.0-alpha.3.nightly.20261220",
                    "0.1.0-alpha.01", "0.1.0-alpha.1.1", "0.2.0-alpha.1", "0.2.0-rc.1", "0.2.0-nightly.20261220",
                    "0.2.0-dev.5+abc", "0.0.1-alpha.5", "0.0.1-alpha.1.2", "0.0.3", "0.0.4", "1.0.0", "v0.1.0", "0.01.0"):
        assert "is not a release" in problem(version, [], ALPHA_1, ON_TRUNK, TAGS, EPICS), version


def test_a_bad_read_fails() -> None:
    for bad in ({"message": "Not Found"}, [{"title": "0.2.0"}], "x"):
        assert "not a list of milestones" in problem("0.2.0", bad, None, ON_TRUNK, TAGS)
        assert "not a list of issues" in problem("0.1.0-alpha.1", [], ALPHA_1, ON_TRUNK, TAGS, bad)


def run(tmp_path: Path, *args: str, branches: str = "main\n") -> subprocess.CompletedProcess:
    releases = tmp_path / "releases"
    if not releases.exists():
        releases.mkdir()
        (releases / "0.1.0-alpha.1.md").write_text(ALPHA_1)
        (releases / "0.1.0-alpha.2.md").write_text(ALPHA_2)
    (tmp_path / "branches.txt").write_text(branches)
    (tmp_path / "tags.txt").write_text("\n".join(sorted(TAGS | {"v0.1.0-alpha.1"})) + "\n")
    (tmp_path / "issues.json").write_text(json.dumps(EPICS))
    return subprocess.run([sys.executable, str(SCRIPT), *args], input="[]", capture_output=True, text=True, check=False)


def check(tmp_path: Path, version: str, **kwargs: str) -> subprocess.CompletedProcess:
    return run(tmp_path, version, "--notes", str(tmp_path / "releases" / f"{version}.md"), "--branches",
               str(tmp_path / "branches.txt"), "--tags", str(tmp_path / "tags.txt"), "--issues",
               str(tmp_path / "issues.json"), **kwargs)


def test_the_command_reads_the_earlier_alphas_and_lists_the_epics(tmp_path: Path) -> None:
    assert check(tmp_path, "0.1.0-alpha.2").returncode == 0
    assert check(tmp_path, "0.1.0-alpha.2", branches="feat/1-x\n").returncode == 1
    (tmp_path / "releases" / "0.1.0-alpha.2.md").write_text(ALPHA_1)
    shipped = check(tmp_path, "0.1.0-alpha.2")
    assert shipped.returncode == 1 and shipped.stdout.startswith("::error::") and "already shipped" in shipped.stdout
    listed = run(tmp_path, "--epics-of", str(tmp_path / "releases" / "0.1.0-alpha.1.md"))
    assert listed.returncode == 0 and listed.stdout.split() == ["2070"]
    assert run(tmp_path, "--epics-of", str(tmp_path / "missing.md")).stdout.split() == []


def test_a_milestone_or_epic_named_twice_has_no_done_state() -> None:
    twice = notes("Milestones", "0.2.0 | Open: running", "0.2.0 | Done: run 11")
    assert "no row for 0.2.0 whose" in problem("0.2.0", [milestone("0.2.0")], twice, ON_TRUNK, TAGS)
    epic_twice = notes("Epics", "#2070 Owed | Open: running", "#2070 Owed before Memory | Done: run 1")
    assert "is not 'Done: <evidence>'" in problem("0.1.0-alpha.1", [], epic_twice, ON_TRUNK, TAGS, EPICS)
