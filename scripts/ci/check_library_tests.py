"""Every script a skill in library/skills ships has a test, or a line in UNTESTED that says why not.

A script is a code file under a skill's scripts/ folder (a known extension, or no extension and a
shebang) that is not a test, a test helper or a file in a test/ folder. It has a test when a test
(a `*.test.*` file) of its skill names it, or names a file that names it: a quoted relative path
resolves from the naming file, any other quoted string matches by file name. The library CI job
runs those tests (.github/workflows/ci.yml).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

SKILLS = Path(__file__).resolve().parents[2] / "library" / "skills"
CODE = {".mjs", ".js", ".ts", ".sh", ".py", ".lean"}
QUOTED = re.compile(r"""["'`]([^"'`\s]+)["'`]""")
TEST = re.compile(r"\.test\.")
TEST_SUPPORT = re.compile(r"\.test(-helper)?\.")

# Paths relative to library/skills.
UNTESTED = {
    "follow-playbook/scripts/worktree-audit.sh":
        "reads the live worktrees, pull requests and chat transcripts of the machine it runs on",
    "show-me-your-work/scripts/log.sh":
        "a short shell helper that appends one escaped row; it had no test in v0.0.1-alpha.1",
}


def _is_test_support(path: Path, folder: Path) -> bool:
    return bool(TEST_SUPPORT.search(path.name)) or "test" in path.relative_to(folder).parts[:-1]


def _is_script(path: Path) -> bool:
    if path.suffix in CODE:
        return True
    with path.open("rb") as fh:
        return not path.suffix and fh.read(2) == b"#!"


def _named(path: Path, files: dict[str, list[Path]]) -> set[Path]:
    named: set[Path] = set()
    for literal in QUOTED.findall(path.read_text(encoding="utf-8", errors="replace")):
        if literal.startswith(("./", "../")):
            named.add((path.parent / literal).resolve())
        else:
            named.update(files.get(literal.rsplit("/", 1)[-1], ()))
    return named


def untested(skills: Path = SKILLS) -> list[str]:
    """The scripts under ``skills`` that no test reaches, as paths relative to ``skills``."""
    found: list[str] = []
    for folder in sorted(skills.glob("*/scripts")):
        every = [p.resolve() for p in folder.rglob("*") if p.is_file() and "node_modules" not in p.parts]
        files: dict[str, list[Path]] = {}
        for p in every:
            files.setdefault(p.name, []).append(p)
        reached: set[Path] = set()
        todo = [p for p in every if TEST.search(p.name)]
        while todo:
            for p in _named(todo.pop(), files) - reached:
                if p.is_file():
                    reached.add(p)
                    todo.append(p)
        found += [str(p.relative_to(skills.resolve())) for p in every
                  if not _is_test_support(p, folder.resolve()) and _is_script(p) and p not in reached]
    return sorted(found)


def problems(skills: Path = SKILLS, listed: dict[str, str] = UNTESTED) -> list[str]:
    missing = untested(skills)
    out = [f"library/skills/{s}: no test names it. Add a test, or list it with the reason in "
           f"UNTESTED of scripts/ci/check_library_tests.py" for s in missing if s not in listed]
    out += [f"library/skills/{s}: listed in UNTESTED but it has a test or is gone. Remove the line"
            for s in listed if s not in missing]
    return out


if __name__ == "__main__":
    found = problems()
    print("\n".join(found) or "Every library script has a test or a listed reason.")
    sys.exit(1 if found else 0)
