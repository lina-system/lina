"""Exercise the release gate with GitHub milestone records and the actual CLI."""

import json
import subprocess
import sys
from pathlib import Path

import pytest

from scripts.release.milestone_closed import problem

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release/milestone_closed.py"
DECLARATION = ROOT / ".github/release-milestones.json"
POLICY = {"first_release": "First release"}
LEGACY = {"v0.0.1-alpha.1", "v0.0.1-alpha.1.1", "v0.1.0-alpha.1", "v0.1.0-alpha.2"}
FIRST = {"title": "First release", "open_issues": 0, "state": "closed"}
ROLLING = {"title": "Rolling", "open_issues": 4, "state": "open"}
NOTES = "# Changes\n\nDone: upgrade and rollback passed on both architectures.\n"


def check_first(records: object, declaration: object = POLICY) -> str | None:
    return problem("0.0.1", NOTES, {"main"}, LEGACY | {"v0.0.1"}, records, declaration)


def test_only_the_exact_first_release_milestone_gates_the_first_tag():
    assert check_first([ROLLING, FIRST], json.loads(DECLARATION.read_text())) is None
    assert check_first([FIRST, ROLLING]) is None
    for title in ("Rolling", "0.0.1", "First release (later)", "first release", "First release "):
        assert "exactly one" in check_first([{**FIRST, "title": title}])


@pytest.mark.parametrize("state,count", [("open", 0), ("closed", 1), ("open", 3)])
def test_closed_state_and_zero_open_issues_are_both_required(state, count):
    incomplete = dict(FIRST, state=state, open_issues=count)
    assert check_first([incomplete, ROLLING])
    assert check_first([incomplete, FIRST])
    assert check_first([FIRST, incomplete])


@pytest.mark.parametrize("records", [
    [], [FIRST, FIRST], {"message": "Not Found"}, None, "failed", [False],
    [{"title": "First release"}], [FIRST, {"title": "bad page"}],
    [dict(FIRST, state="unknown")], [dict(FIRST, open_issues=False)],
    [dict(FIRST, open_issues=-1)], [dict(FIRST, open_issues="0")],
])
def test_bad_or_duplicate_milestone_data_cannot_authorize_a_release(records):
    assert check_first(records)


@pytest.mark.parametrize("declared", [
    None, [], {}, {"first_release": "Rolling"}, {"first_release": ["First release"]},
    {"0.0.1": ["First release"]}, {**POLICY, "0.1.0": ["Some topic"]},
])
def test_the_declaration_cannot_substitute_or_add_topics(declared):
    assert check_first([FIRST, ROLLING], declared)


@pytest.mark.parametrize("version", [
    "0.1.0-alpha.0", "0.1.0-alpha.1", "0.1.0-alpha.2", "0.1.0-alpha.3.dev.4310+abc",
    "0.1.0-alpha.3.dev", "0.1.0-alpha.3.nightly.20261220", "0.1.0-alpha.01",
    "0.1.0-alpha.1.1", "0.2.0-alpha.1", "0.0.1-rc.1", "0.0.1-nightly.20261220",
    "0.0.1-dev.5+abc", "0.0.1-dev", "0.0.1+abc", "0.0.1-alpha.1", "0.0.1-alpha.1.1",
    "v0.0.1", "0.01.0", "00.0.1", "0.0.01", "0.0.0", "0.0.1\n", "0.0.١", "0.1", "",
])
def test_only_canonical_stable_versions_can_be_tagged(version):
    assert "not a stable release" in problem(version, NOTES, {"main"}, LEGACY, [FIRST], POLICY)


@pytest.mark.parametrize("branches", [set(), {"dev"}, {"release/0.1"}, {"feature"}, {"main-old"}])
@pytest.mark.parametrize("version", ["0.0.1", "0.0.2", "0.1.0", "1.0.0"])
def test_each_kind_of_release_must_be_on_main(branches, version):
    assert "not on main" in problem(version, NOTES, branches, {"v0.0.1"}, [FIRST], POLICY)


@pytest.mark.parametrize("previous,version", [
    ("0.0.1", "0.0.2"), ("0.0.9", "0.0.10"), ("0.0.2", "0.1.0"),
    ("0.1.0", "0.1.1"), ("0.1.9", "0.2.0"), ("0.9.9", "0.10.0"),
    ("0.0.1", "1.0.0"), ("1.2.3", "2.0.0"), ("1.0.0", "1.0.1"),
])
def test_later_releases_need_evidence_and_no_milestone_table(previous, version):
    tags = LEGACY | {"v0.0.1", f"v{previous}", f"v{version}"}
    assert problem(version, NOTES, {"main"}, tags, None, None) is None
    assert problem(version, NOTES, {"main"}, tags, [ROLLING], {}) is None


@pytest.mark.parametrize("tags,version", [
    (LEGACY, "0.0.2"), (LEGACY, "0.1.0"), (LEGACY, "1.0.0"),
    ({"v0.0.1"}, "0.0.3"), ({"v0.0.1"}, "0.2.0"), ({"v0.0.1"}, "0.1.1"),
    ({"v0.0.1"}, "1.0.1"), ({"v0.0.1"}, "2.0.0"), ({"v0.0.2"}, "0.0.1"),
    ({"v0.1.0", "v0.1.9", "v0.1.10"}, "0.1.8"),
])
def test_no_missing_predecessor_skipped_number_or_backwards_release(tags, version):
    assert problem(version, NOTES, {"main"}, tags | {f"v{version}"}, [FIRST], POLICY)


@pytest.mark.parametrize("notes", [
    "", "Done:", "Done:  \nmore", "Open: pending", "Not Done: pending",
    "## Epics\n| #1 | Done: old |", "## Milestones\n| Rolling | Done: unrelated |",
    "Done:\nDone: later", "Done: earlier\nDone:", "Done: one\nDone: two",
])
@pytest.mark.parametrize("version", ["0.0.1", "0.0.2"])
def test_missing_ambiguous_or_table_evidence_is_refused(notes, version):
    assert "evidence" in problem(version, notes, {"main"}, {"v0.0.1"}, [FIRST], POLICY)


def test_cli_reads_only_the_inputs_required_for_that_release(tmp_path):
    branches, tags = tmp_path / "branches", tmp_path / "tags"
    notes, declared = tmp_path / "notes", tmp_path / "declared"

    def run(version, payload=""):
        return subprocess.run(
            [sys.executable, SCRIPT, version, "--notes", notes, "--branches", branches,
             "--tags", tags, "--declared", declared],
            input=payload, capture_output=True, text=True, check=False,
        )

    branches.write_text("main\n")
    tags.write_text("v0.1.0-alpha.2\nv0.0.1\n")
    payload = json.dumps([ROLLING, FIRST])
    notes.write_text(NOTES)
    assert run("0.0.1", payload).returncode == 1
    declared.write_text(json.dumps(POLICY))
    notes.unlink()
    assert run("0.0.1", payload).returncode == 1
    notes.write_text("Done: \n")
    assert run("0.0.1", payload).returncode == 1
    notes.write_text(NOTES)
    assert run("0.0.1", payload).returncode == 0
    for bad in ("", "{", "[]", json.dumps([ROLLING]), json.dumps([dict(FIRST, state="open")])):
        result = run("0.0.1", bad)
        assert result.returncode == 1 and result.stdout.startswith("::error::")
    declared.write_text("{")
    assert run("0.0.1", payload).returncode == 1
    notes.unlink()
    assert run("0.0.2").returncode == 1
    notes.write_text(NOTES)
    assert run("0.0.2").returncode == 0
    branches.write_text("topic\n")
    assert run("0.0.2").returncode == 1
