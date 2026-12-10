from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_skill_homes.py"
SKILLS = """
    follow-playbook which-skill architect arena benchmark-checklist blast-radius correct
    create-formal-verification-skill create-verification-skill figure-it-out interrogate
    maintain-formal-verification-skill maintain-verification-skill no-comments show-me-your-work
    statechart swarm tdd typescript-best-practices principle-attack-the-premise
    principle-boundary-discipline principle-build-the-lever principle-encode-lessons-in-structure
    principle-exhaust-the-design-space principle-experience-first principle-explain-the-number
    principle-fix-root-causes principle-foundational-thinking principle-guard-the-context-window
    principle-laziness-protocol principle-make-operations-idempotent
    principle-migrate-callers-then-delete-legacy-apis principle-minimize-reader-load
    principle-model-the-domain principle-never-block-on-the-human
    principle-outcome-oriented-execution principle-prove-it-works
    principle-redesign-from-first-principles principle-separate-before-serializing-shared-state
    principle-sequence-verifiable-units principle-subtract-before-you-add
    principle-test-behavior-not-implementation principle-type-system-discipline
""".split()


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> None:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        stdin=subprocess.DEVNULL,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, (args, proc.stderr)


def _commit(repo: Path, files: dict[str, str | None]) -> None:
    for rel, data in files.items():
        path = repo / rel
        if data is None:
            _git(repo, "rm", "-q", "--", rel)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data, encoding="utf-8")
        _git(repo, "add", "--", rel)
    _git(repo, "commit", "-q", "-m", "step")


def _skill(name: str, body: str = "") -> str:
    return f"---\nname: {name}\n---\n{body}"


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _git(root, "config", "user.email", "t@example.com")
    _git(root, "config", "user.name", "t")
    files = {f"library/skills/{name}/SKILL.md": _skill(name) for name in SKILLS}
    files["notes/mention.md"] = "Ask the architect.\n"
    files["other/delivery/SKILL.md"] = _skill("delivery")
    _commit(root, files)
    return root


def _run(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        cwd=cwd,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )


def test_one_home_each_passes(repo: Path):
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 0, proc.stderr


def test_a_deleted_skill_fails(repo: Path):
    _commit(repo, {"library/skills/tdd/SKILL.md": None})
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 1, proc.stderr
    assert "library/skills/tdd/SKILL.md is missing" in proc.stderr


def test_a_second_folder_fails(repo: Path):
    _commit(repo, {"outside/architect/SKILL.md": "A copy.\n"})
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 1, proc.stderr
    assert "outside/architect/SKILL.md: second folder of architect" in proc.stderr


def test_a_renamed_copy_fails_on_its_frontmatter_name_only(repo: Path):
    _commit(repo, {"outside/renamed/SKILL.md": _skill("swarm", "name: tdd\n")})
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 1, proc.stderr
    assert "outside/renamed/SKILL.md: names the skill swarm" in proc.stderr
    assert "names the skill tdd" not in proc.stderr


def test_an_inline_comment_does_not_hide_the_name(repo: Path):
    _commit(repo, {"outside/renamed/SKILL.md": "---\nname: swarm # copied skill\n---\n"})
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 1, proc.stderr
    assert "outside/renamed/SKILL.md: names the skill swarm" in proc.stderr


def test_a_comment_after_a_quoted_name_does_not_hide_it(repo: Path):
    for line in ('name: "swarm" # copied skill', "name: 'swarm' # copied skill"):
        _commit(repo, {"outside/renamed/SKILL.md": f"---\n{line}\n---\n"})
        proc = _run(repo, "--root", str(repo))
        assert proc.returncode == 1, proc.stderr
        assert "names the skill swarm" in proc.stderr


def test_a_hash_inside_quotes_is_part_of_the_name(repo: Path):
    _commit(repo, {"outside/renamed/SKILL.md": '---\nname: "swarm # not"\n---\n'})
    proc = _run(repo, "--root", str(repo))
    assert proc.returncode == 0, proc.stderr


def test_a_repo_with_no_skills_names_every_one(tmp_path: Path):
    root = tmp_path / "empty"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    proc = _run(root, "--root", str(root))
    assert proc.returncode == 1, proc.stderr
    missing = [line for line in proc.stderr.splitlines() if line.endswith(" is missing")]
    assert missing == [f"library/skills/{name}/SKILL.md is missing" for name in SKILLS]


def test_this_repository_passes(tmp_path: Path):
    proc = _run(tmp_path)
    assert proc.returncode == 0, proc.stderr
