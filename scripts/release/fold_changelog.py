"""Folds changelog.d/<issue>.md fragments into CHANGELOG.md and deletes them (docs/development/versioning.md)."""

from __future__ import annotations

import re
import sys
from pathlib import Path

KINDS = ("Added", "Changed", "Fixed", "Removed")
# One issue may have several fragments, `<issue>-<part>.md`.
NAME = re.compile(r"([1-9][0-9]*)(-[a-z0-9-]+)?\.md")

def bullets(text: str) -> dict[str, list[str]]:
    found: dict[str, list[str]] = {}
    kind = None
    for line in text.splitlines():
        if head := re.fullmatch(r"### (\w+)", line.strip()):
            kind = head.group(1)
            if kind not in KINDS:
                raise ValueError(f"unknown heading ### {kind}")
        elif line.strip():
            if kind is None:
                raise ValueError(f"a change before its ### heading: {line.strip()[:60]}")
            if line.startswith("- "):
                found.setdefault(kind, []).append(line)
            elif kind not in found:
                raise ValueError(f"text before the first bullet of ### {kind}: {line.strip()[:60]}")
            else:
                found[kind][-1] += "\n" + line
    return found

def fragments(root: Path) -> list[Path]:
    """The fragments of `root` by issue, then by name. scripts/ci/check_changelog.py holds pull requests to the same rules."""
    found: list[tuple[int, str, Path]] = []
    wrong: list[str] = []
    for file in (root / "changelog.d").glob("*.md"):
        if file.name == "README.md":
            continue
        try:
            if (name := NAME.fullmatch(file.name)) is None:
                raise ValueError("the name must be <issue>.md or <issue>-<part>.md")
            bullets(file.read_text())
        except ValueError as error:
            wrong.append(f"changelog.d/{file.name}: {error}")
        else:
            found.append((int(name[1]), file.stem, file))
    if wrong:
        raise ValueError("; ".join(sorted(wrong)))
    return [file for _, _, file in sorted(found)]

def fold(changelog: str, version: str, fragments: list[str]) -> str:
    start = changelog.index(f"## [{version}]")
    end = changelog.find("\n## ", start + 1)
    end = len(changelog) if end < 0 else end + 1
    section = changelog[start:end]
    adds: dict[str, list[str]] = {}
    for text in fragments:
        for kind, lines in bullets(text).items():
            adds.setdefault(kind, []).extend(lines)
    for kind in KINDS:
        if kind not in adds:
            continue
        block, head = "\n".join(adds[kind]) + "\n", f"### {kind}\n"
        at = section.find(head)
        if at >= 0:
            after = section.find("\n### ", at + len(head))
            after = len(section) if after < 0 else after + 1
            section = section[:after].rstrip("\n") + "\n" + block + "\n" + section[after:]
        else:
            later = [section.find(f"### {k}\n") for k in (*KINDS[KINDS.index(kind) + 1 :], "Known issues")]
            at = min([i for i in later if i > 0] or [len(section)])
            section = section[:at] + head + "\n" + block + "\n" + section[at:]
    return changelog[:start] + section.rstrip("\n") + "\n\n" + changelog[end:].lstrip("\n")

def main() -> int:
    version = sys.argv[1] if len(sys.argv) > 1 else "Unreleased"
    root = Path(sys.argv[2] if len(sys.argv) > 2 else ".")
    try:
        files = fragments(root)
    except ValueError as error:
        sys.exit(str(error))
    if files:
        path = root / "CHANGELOG.md"
        path.write_text(fold(path.read_text(), version, [file.read_text() for file in files]))
        for file in files:
            file.unlink()
    print(f"folded {len(files)} fragments into ## [{version}]")
    return 0

if __name__ == "__main__":
    sys.exit(main())
