#!/usr/bin/env python3
"""Fail when a coding skill is missing from library/skills or has a second place in the tree.

    python3 scripts/ci/check_skill_homes.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

HOMES = "library/skills"
CODING_SKILLS = (
    "follow-playbook",
    "which-skill",
    "architect",
    "arena",
    "benchmark-checklist",
    "blast-radius",
    "correct",
    "create-formal-verification-skill",
    "create-verification-skill",
    "figure-it-out",
    "interrogate",
    "maintain-formal-verification-skill",
    "maintain-verification-skill",
    "no-comments",
    "show-me-your-work",
    "statechart",
    "swarm",
    "tdd",
    "typescript-best-practices",
    "principle-attack-the-premise",
    "principle-boundary-discipline",
    "principle-build-the-lever",
    "principle-encode-lessons-in-structure",
    "principle-exhaust-the-design-space",
    "principle-experience-first",
    "principle-explain-the-number",
    "principle-fix-root-causes",
    "principle-foundational-thinking",
    "principle-guard-the-context-window",
    "principle-laziness-protocol",
    "principle-make-operations-idempotent",
    "principle-migrate-callers-then-delete-legacy-apis",
    "principle-minimize-reader-load",
    "principle-model-the-domain",
    "principle-never-block-on-the-human",
    "principle-outcome-oriented-execution",
    "principle-prove-it-works",
    "principle-redesign-from-first-principles",
    "principle-separate-before-serializing-shared-state",
    "principle-sequence-verifiable-units",
    "principle-subtract-before-you-add",
    "principle-test-behavior-not-implementation",
    "principle-type-system-discipline",
)


def frontmatter_name(text: str) -> str | None:
    lines = text.splitlines()
    if not lines or lines[0].rstrip() != "---":
        return None
    name = None
    for line in lines[1:]:
        if line.rstrip() == "---":
            return name
        if line.startswith("name:"):
            name = yaml_scalar(line.removeprefix("name:"))
    return None


def yaml_scalar(raw: str) -> str:
    value = raw.strip()
    if not value:
        return ""
    quote = value[0]
    if quote in "\"'":
        out: list[str] = []
        i = 1
        while i < len(value):
            if quote == "'" and value.startswith("''", i):
                out.append("'")
                i += 2
                continue
            if quote == '"' and value[i] == "\\" and i + 1 < len(value):
                out.append(value[i + 1])
                i += 2
                continue
            if value[i] == quote:
                return "".join(out)
            out.append(value[i])
            i += 1
        return "".join(out)
    cut = re.search(r"[ \t]+#", value)
    return value[: cut.start()].strip() if cut else value.strip()


def check(root: Path) -> list[str]:
    tracked = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, text=True, encoding="utf-8", check=True
    ).stdout.split("\0")
    errors = [
        f"{HOMES}/{name}/SKILL.md is missing" for name in CODING_SKILLS if f"{HOMES}/{name}/SKILL.md" not in tracked
    ]
    for path in tracked:
        *folders, file = path.split("/")
        if file != "SKILL.md":
            continue
        folder = folders[-1] if folders else None
        if folder in CODING_SKILLS and path != f"{HOMES}/{folder}/SKILL.md":
            errors.append(f"{path}: second folder of {folder}")
        if not (root / path).is_file():
            continue
        name = frontmatter_name((root / path).read_text(encoding="utf-8", errors="replace"))
        if name in CODING_SKILLS and name != folder:
            errors.append(f"{path}: names the skill {name}")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    errors = check(parser.parse_args().root)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(f"\n{len(errors)} problem(s). Each coding skill has one home: {HOMES}/<name>/SKILL.md.", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
