"""Exercise search and publication checks against real, temporary merge graphs."""

import subprocess
from pathlib import Path

import pytest

from scripts.ci.revert_search import Unproved, inverse, search

FAILURE = "CI script tests\n"


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout.strip()


def commit(message):
    git("add", "-A")
    git("commit", "-qm", message)
    return git("rev-parse", "HEAD")


@pytest.fixture
def green(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    git("init", "-q", "-b", "main")
    git("config", "user.name", "Trial")
    git("config", "user.email", "trial@example.invalid")
    Path("seed").write_text("seed\n")
    return commit("green")


def merge(base, branch, path=None, *, rename=False):
    git("switch", "-qc", branch, base)
    target = Path(path or branch)
    target.parent.mkdir(parents=True, exist_ok=True)
    if rename:
        target.rename("ordinary")
    else:
        target.write_text(branch + "\n")
    side = commit(branch)
    git("switch", "-q", "main")
    git("merge", "-q", "--no-ff", "-m", "merge " + branch, branch)
    return git("rev-parse", "HEAD"), side


def fails_with(*paths):
    def probe_all(shas):
        trees = [git("ls-tree", "-r", "--name-only", sha).splitlines() for sha in shas]
        return [FAILURE if set(paths).issubset(files) else "" for files in trees]

    return probe_all


def test_checks_each_merge_repeats_culprit_and_isolates_its_pr(green):
    first, _ = merge(green, "first")
    bad, side = merge(green, "bad")
    tip, later = merge(green, "later")
    seen = []

    def probe_all(shas):
        seen.append(shas)
        return fails_with("bad")(shas)

    Path("dirty").write_text("keep")
    git("add", "dirty")
    assert search(green, tip, probe_all, FAILURE) == bad
    assert seen == [[green, first, bad, tip], [bad, side, later]]
    assert inverse(tip, bad) == (side, [{"path": "bad", "type": "blob", "mode": "100644", "sha": None}])
    assert git("rev-parse", "HEAD") == tip
    assert git("status", "--porcelain") == "A  dirty"


@pytest.mark.parametrize("answers,reason", [
    ([FAILURE, FAILURE, FAILURE], "last green"),
    (["", "", ""], "did not reproduce"),
    (["", FAILURE, ""], "Unstable"),
    (["", FAILURE, FAILURE.rstrip()], "multiple"),
    (["", "", FAILURE, "", FAILURE], "repeat"),
    (["", "", FAILURE, FAILURE, "other"], "differently"),
    (["", FAILURE, FAILURE, FAILURE, FAILURE, FAILURE], "later PR"),
])
def test_inconclusive_runs(green, answers, reason):
    merge(green, "first")
    tip, _ = merge(green, "second")
    responses = iter(answers)
    with pytest.raises(Unproved, match=reason):
        search(green, tip, lambda shas: [next(responses) for _ in shas], FAILURE)


def test_joint_failure_only_occurs_with_both_prs(green):
    merge(green, "first")
    merge(green, "between")
    tip, _ = merge(green, "second")
    with pytest.raises(Unproved, match="together"):
        search(green, tip, fails_with("first", "second"), FAILURE)


@pytest.mark.parametrize("path,reason", [
    ("nested/odd\nname/Migrations/001.sql", "migration"),
    (".github/workflows/ci.yml", "workflow"),
])
@pytest.mark.parametrize("rename", [False, True])
@pytest.mark.parametrize("position", ["before", "culprit", "after"])
def test_protected_paths_across_range(green, path, reason, rename, position):
    if rename:
        target = Path(path)
        target.parent.mkdir(parents=True)
        target.write_text("existing")
        green = commit("existing")
    if position == "before":
        merge(green, "protected", path, rename=rename)
    if position == "culprit":
        bad, _ = merge(green, "bad", path, rename=rename)
    else:
        bad, _ = merge(green, "bad")
    tip = merge(green, "protected", path, rename=rename)[0] if position == "after" else bad
    with pytest.raises(Unproved, match=reason):
        search(green, tip, lambda shas: pytest.fail("protected history reached probe"), FAILURE)
    with pytest.raises(Unproved, match=reason):
        inverse(tip, bad)


@pytest.mark.parametrize("path,reason", [("shared", "conflicts"), ("different", "dependency")])
def test_later_pull_builds_on_suspect(green, path, reason):
    bad, side = merge(green, "bad", "shared")
    tip, _ = merge(side, "later", path)
    with pytest.raises(Unproved, match=reason):
        search(green, tip, fails_with("shared"), FAILURE)
    with pytest.raises(Unproved, match=reason):
        inverse(tip, bad)


def test_merge_resolution_adds_unprobed_edits(green):
    merge(green, "bad")
    Path("extra").write_text("manual resolution")
    git("add", "extra")
    git("commit", "--amend", "--no-edit", "-q")
    tip = git("rev-parse", "HEAD")
    with pytest.raises(Unproved, match="resolution"):
        search(green, tip, fails_with("bad"), FAILURE)
    with pytest.raises(Unproved, match="resolution"):
        inverse(tip, tip)


def test_invalid_ranges(green):
    tip, side = merge(green, "bad")
    Path("direct").write_text("direct")
    direct = commit("direct")
    for start, end in [(side, tip), (green, direct), (tip, green), (tip, tip), ("--all", tip), ("0" * 40, tip)]:
        with pytest.raises(Unproved):
            search(start, end, lambda shas: pytest.fail("invalid history reached probe"), FAILURE)
    for end, candidate in [(direct, tip), (tip, side), (tip, "--all"), (green, tip)]:
        with pytest.raises(Unproved):
            inverse(end, candidate)
    with pytest.raises(Unproved, match="signature"):
        search(green, tip, lambda shas: pytest.fail("empty signature reached probe"), "")


def test_inverse_restores_modes_deletions_and_renames(green):
    Path("tool").write_text("original")
    Path("tool").chmod(0o755)
    base = commit("executable")
    git("switch", "-qc", "bad")
    Path("tool").chmod(0o644)
    Path("tool").write_text("changed")
    Path("seed").rename("added")
    side = commit("bad")
    git("switch", "-q", "main")
    git("merge", "-q", "--no-ff", "-m", "merge bad", "bad")
    bad = git("rev-parse", "HEAD")
    tip, _ = merge(base, "later")
    for end in (bad, tip):
        assert inverse(end, bad) == (side, [
            {"path": "added", "type": "blob", "mode": "100644", "sha": None},
            {"path": "seed", "type": "blob", "mode": "100644", "sha": git("rev-parse", base + ":seed")},
            {"path": "tool", "type": "blob", "mode": "100755", "sha": git("rev-parse", base + ":tool")},
        ])
