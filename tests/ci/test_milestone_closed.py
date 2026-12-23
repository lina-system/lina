"""scripts/release/milestone_closed.py: which release tags docs/development/versioning.md allows."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release" / "milestone_closed.py"
sys.path.insert(0, str(SCRIPT.parent))

from milestone_closed import declaration_problem, problem

DECLARED = SCRIPT.parents[2] / ".github" / "release-milestones.json"
ON_TRUNK = {"main"}
TAGS = {"v0.0.1-alpha.1", "v0.0.1-alpha.1.1"}
# A release with one milestone, titled exactly with its version.
ONE_EACH = {version: [version] for version in ("0.1.0", "0.1.1", "0.2.0")}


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
TOPICS = ["01. Icarus | Sessions (0.1.0)", "02. Moirai | Memory (0.1.0)", "03. LINA | Acceptance (0.1.0)"]
# What GitHub lists beside the topics of 0.1.0: the closed milestone they replaced, upkeep, work without a target
# version and another version's topic.
BESIDE = [milestone("0.1.0"), milestone("Upkeep (rolling)", 11, "open"), milestone("Feed | Sources (later)", 14, "open"),
          milestone("01. World | Timeline (0.2.0)", 3, "open")]


def topic_rows(*titles: str) -> str:
    return notes("Milestones", *(title.replace("|", r"\|") + " | Done: run 9" for title in titles))


def with_line(text: str, line: str) -> str:
    """The notes with one more line at the end of their table."""
    return text.replace("\n\n## Install", f"\n{line}\n\n## Install")


def topic_release(milestones: list[dict], text: str | None = None, titles: list[str] = TOPICS) -> str | None:
    text = topic_rows(*TOPICS) if text is None else text
    return problem("0.1.0", milestones, text, ON_TRUNK, TAGS, declared={"0.1.0": titles})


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
    assert problem("0.1.0", done, zero, ON_TRUNK, TAGS, declared=ONE_EACH) is None
    assert "'0.1.0', which still has 3 open issues" in problem("0.1.0", [milestone("0.1.0", 3, "open")], zero, ON_TRUNK, TAGS, declared=ONE_EACH)
    assert "'0.1.0', which is not closed" in problem("0.1.0", [milestone("0.1.0", 0, "open")], zero, ON_TRUNK, TAGS, declared=ONE_EACH)
    assert "no row for 0.1.0 whose" in problem("0.1.0", done, None, ON_TRUNK, TAGS, declared=ONE_EACH)
    assert "no row for 0.1.0 whose" in problem("0.1.0", done, notes("Milestones", "0.1.0 | Open: x"), ON_TRUNK, TAGS, declared=ONE_EACH)
    for other in (["0.1.0 Memory"], ["0.1.01", "0.10.0"], ["M5 Always on"]):
        assert "0 milestones are titled '0.1.0'" in problem("0.1.0", [milestone(t) for t in other], zero, ON_TRUNK, TAGS, declared=ONE_EACH)
    two = notes("Milestones", "0.2.0 | Done: run 11", "0.1.0 | Done: earlier")
    assert "'0.1.0', which still has 1 open issues" in problem(
        "0.2.0", [milestone("0.2.0"), milestone("0.1.0", 1, "open")], two, ON_TRUNK, TAGS, declared=ONE_EACH)
    assert "not on main" in problem("0.2.0", [milestone("0.2.0")], two, {"release/0.1"}, TAGS, declared=ONE_EACH)


def test_a_fix_release_follows_the_one_before_on_its_release_branch() -> None:
    fix = notes("Milestones", "0.1.1 | Done: run 13")
    after = TAGS | {"v0.1.0"}
    assert problem("0.1.1", [milestone("0.1.0"), milestone("0.1.1")], fix, {"release/0.1"}, after, declared=ONE_EACH) is None
    assert "0 milestones are titled '0.1.1'" in problem("0.1.1", [milestone("0.1.0")], fix, {"release/0.1"}, after, declared=ONE_EACH)
    assert "v0.1.0, which is not tagged" in problem("0.1.1", [milestone("0.1.1")], fix, {"release/0.1"}, TAGS, declared=ONE_EACH)
    for branches in ({"main"}, {"dev"}, {"release/0.2"}, set()):
        assert "not on release/0.1" in problem("0.1.1", [milestone("0.1.1")], fix, branches, after, declared=ONE_EACH)


def test_a_release_closes_every_topic_declared_for_it() -> None:
    done = [milestone(title) for title in TOPICS]
    assert topic_release(done + BESIDE) is None
    for index, title in enumerate(TOPICS):
        others = done[:index] + done[index + 1:] + BESIDE
        assert f"0 milestones are titled {title!r}" in topic_release(others)
        assert f"{title!r}, which still has 2 open issues" in topic_release([*others, milestone(title, 2, "open")])
        assert f"{title!r}, which is not closed" in topic_release([*others, milestone(title, 0, "open")])
    assert "'0.1.0', which still has 1 open issues" in topic_release([*done, milestone("0.1.0", 1, "open")])


def test_the_declared_topics_are_the_complete_ordered_set() -> None:
    done = [milestone(title) for title in TOPICS] + BESIDE
    first, second, third = TOPICS
    for titles in ([first, third], [second, third], [first, first, second, third], [second, first, third]):
        assert "in place" in topic_release(done, titles=titles), titles
    for titles in ([*TOPICS, "Upkeep (rolling)"], [*TOPICS, "Feed | Sources (later)"], [*TOPICS, "04. World (0.2.0)"],
                   ["0.1.0", *TOPICS], ["0.1.0", "0.1.0"], ["Icarus (0.1.0)"]):
        assert "not a numbered topic of 0.1.0" in topic_release(done, titles=titles), titles
    # The last topic left out leaves no gap in the numbers: GitHub's own list shows it.
    for titles in ([first, second], ["0.1.0"]):
        assert f"{third!r} carries 0.1.0 but is not declared" in topic_release(done[2:] + done[:2], titles=titles)
    assert "'Nodes (0.1.0)' carries 0.1.0 but is not declared" in topic_release([*done, milestone("Nodes (0.1.0)")])


def test_a_release_without_a_declaration_is_refused() -> None:
    closed = [milestone("0.2.0")]
    two = notes("Milestones", "0.2.0 | Done: run 11")
    for declared in ({}, {"0.1.0": TOPICS}, {"0.2.0": []}):
        assert "declares no milestones for 0.2.0" in problem("0.2.0", closed, two, ON_TRUNK, TAGS, declared=declared)
    for bad in ([], {"0.2.0": "0.2.0"}, {"0.2.0": [7]}):
        assert "not lists of titles" in problem("0.2.0", closed, two, ON_TRUNK, TAGS, declared=bad)


def test_the_notes_hold_the_evidence_of_every_topic_in_order() -> None:
    done = [milestone(title) for title in TOPICS] + BESIDE
    first, second, third = TOPICS
    for index, title in enumerate(TOPICS):
        assert f"no row for {title} whose" in topic_release(done, topic_rows(*TOPICS[:index], *TOPICS[index + 1:]))
        assert f"no row for {title} whose" in topic_release(done, topic_rows(*TOPICS, title))
    assert f"no row for {first} whose" in topic_release(done, notes("Milestones", "0.1.0 | Done: run 9"))
    assert "not in the declared order" in topic_release(done, topic_rows(second, first, third))
    for other in ("Upkeep (rolling)", "Feed | Sources (later)"):
        assert f"names {other!r}, which is no version's milestone" in topic_release(done, topic_rows(*TOPICS, other))
    assert "'01. World | Timeline (0.2.0)', which still has 3" in topic_release(
        done, topic_rows(*TOPICS, "01. World | Timeline (0.2.0)"))


def test_no_line_of_a_notes_table_is_skipped() -> None:
    done = [milestone(title) for title in TOPICS] + BESIDE
    first = TOPICS[0].replace("|", r"\|")
    for state in ("", "-", "Open: failed"):
        assert f"no row for {TOPICS[0]} whose" in topic_release(done, with_line(topic_rows(*TOPICS), f"| {first} | {state} |"))
    for line in (f"| {TOPICS[0]} | Open: failed |", f"| {first} | Open: failed | note |", f"| {first} | Open: failed",
                 f"{first} | Open: failed |", "| Feed | Sources (later) | Open: x |"):
        assert f"{line!r}, which is not a row of two cells" in topic_release(done, with_line(topic_rows(*TOPICS), line))
    assert "names 'Upkeep (rolling)', which is no version's" in topic_release(
        done, with_line(topic_rows(*TOPICS), "| Upkeep (rolling) | |"))
    for line, reason in (("| #2070 Owed | |", "is not 'Done: <evidence>'"),
                         ("| #2072 Memory | Open: x | note |", "which is not a row of two cells")):
        assert reason in problem("0.1.0-alpha.1", [], with_line(ALPHA_1, line), ON_TRUNK, TAGS, EPICS)


def test_an_alpha_ships_an_epic_of_a_topic_declared_for_0_1_0() -> None:
    def alpha(title: str, titles: list[str] = TOPICS) -> str | None:
        epic = [issue(2070, milestone_title=title)]
        return problem("0.1.0-alpha.1", [], ALPHA_1, ON_TRUNK, TAGS, epic, declared={"0.1.0": titles})

    # The alphas released before the topics shipped epics of the milestone titled 0.1.0.
    for title in ("0.1.0", *TOPICS):
        assert alpha(title) is None
    for title in ("Upkeep (rolling)", "Feed | Sources (later)", "01. World | Timeline (0.2.0)", "04. Nodes (0.1.0)"):
        assert "not an epic of milestone 0.1.0" in alpha(title)
    assert "not a numbered topic" in alpha("Upkeep (rolling)", [*TOPICS, "Upkeep (rolling)"])


def test_the_repository_declares_well_formed_sets() -> None:
    declared = json.loads(DECLARED.read_text())
    assert "0.1.0" in declared
    assert {version: declaration_problem(version, declared) for version in declared} == dict.fromkeys(declared)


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
    (tmp_path / "declared.json").write_text(json.dumps({"0.1.0": TOPICS}))
    listed = json.dumps([milestone(title) for title in TOPICS] + BESIDE)
    return subprocess.run([sys.executable, str(SCRIPT), *args], input=listed, capture_output=True, text=True, check=False)


def check(tmp_path: Path, version: str, **kwargs: str) -> subprocess.CompletedProcess:
    return run(tmp_path, version, "--notes", str(tmp_path / "releases" / f"{version}.md"), "--branches",
               str(tmp_path / "branches.txt"), "--tags", str(tmp_path / "tags.txt"), "--issues",
               str(tmp_path / "issues.json"), "--declared", str(tmp_path / "declared.json"), **kwargs)


def test_the_command_reads_the_earlier_alphas_and_lists_the_epics(tmp_path: Path) -> None:
    assert check(tmp_path, "0.1.0-alpha.2").returncode == 0
    assert check(tmp_path, "0.1.0-alpha.2", branches="feat/1-x\n").returncode == 1
    (tmp_path / "releases" / "0.1.0-alpha.2.md").write_text(ALPHA_1)
    shipped = check(tmp_path, "0.1.0-alpha.2")
    assert shipped.returncode == 1 and shipped.stdout.startswith("::error::") and "already shipped" in shipped.stdout
    listed = run(tmp_path, "--epics-of", str(tmp_path / "releases" / "0.1.0-alpha.1.md"))
    assert listed.returncode == 0 and listed.stdout.split() == ["2070"]
    assert run(tmp_path, "--epics-of", str(tmp_path / "missing.md")).stdout.split() == []


def test_the_command_checks_a_release_against_the_declared_topics(tmp_path: Path) -> None:
    assert run(tmp_path, "--epics-of", str(tmp_path / "missing.md")).returncode == 0
    (tmp_path / "releases" / "0.1.0.md").write_text(topic_rows(*TOPICS))
    passed = check(tmp_path, "0.1.0")
    assert passed.returncode == 0, passed.stdout + passed.stderr
    (tmp_path / "releases" / "0.1.0.md").write_text(topic_rows(*TOPICS[:2]))
    refused = check(tmp_path, "0.1.0")
    assert refused.returncode == 1 and f"no row for {TOPICS[2]} whose" in refused.stdout


def test_a_milestone_or_epic_named_twice_has_no_done_state() -> None:
    twice = notes("Milestones", "0.2.0 | Open: running", "0.2.0 | Done: run 11")
    assert "no row for 0.2.0 whose" in problem("0.2.0", [milestone("0.2.0")], twice, ON_TRUNK, TAGS, declared=ONE_EACH)
    epic_twice = notes("Epics", "#2070 Owed | Open: running", "#2070 Owed before Memory | Done: run 1")
    assert "is not 'Done: <evidence>'" in problem("0.1.0-alpha.1", [], epic_twice, ON_TRUNK, TAGS, EPICS)
