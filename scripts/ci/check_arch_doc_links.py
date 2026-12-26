#!/usr/bin/env python3
"""Verify docs/ARCHITECTURE*.md <-> docs/README.md <-> detailed docs links and parity.

    python3 scripts/ci/check_arch_doc_links.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path

ARCH_EN = "docs/ARCHITECTURE.md"

EXEMPT_SECTIONS = frozenset({
    "design-principles",
    "structure-and-execution",
    "data-and-memory",
    "safety-and-boundaries",
    "library-and-extensions",
})

COMPONENT_DOCS = frozenset({
    "agents/README.md",
    "apps/README.md",
    "apps/native/README.md",
    "contracts/README.md",
    "core/README.md",
    "services/README.md",
    "services/helper/macos/README.md",
})

NON_ARCH_DOCS = frozenset({
    "docs/core/browser.md",
    "docs/core/grade.md",
})

MAP_EXTRA_SECTIONS = frozenset({
    "development-and-evaluation-tools",
    "operations-and-delivery",
})

TOP_LEVEL_PAIRS = ("MANIFESTO", "AGENT-ROLES", "WORKFLOWS")
TOP_LEVEL_DOCS = (
    "docs/MANIFESTO.md",
    "docs/MANIFESTO.ko.md",
    "docs/ARCHITECTURE.md",
    "docs/ARCHITECTURE.ko.md",
    "docs/AGENT-ROLES.md",
    "docs/AGENT-ROLES.ko.md",
    "docs/WORKFLOWS.md",
    "docs/WORKFLOWS.ko.md",
)
EXTRA_LINK_CHECKED_DOCS = (
    "README.md",
    "docs/api/README.md",
    "docs/design/README.md",
    "docs/MANIFESTO.md",
    "docs/MANIFESTO.ko.md",
)
_ARCH_FORBIDDEN_RE = re.compile(r"\bnot yet\b|아직 구현|아직 없", re.IGNORECASE)
_TOP_LEVEL_HYGIENE_RULES = (
    (re.compile(r"하위 에이전트"), "use `서브에이전트` instead of `하위 에이전트`"),
    (re.compile(r"상시 업무"), "use `루틴` instead of `상시 업무`"),
    (re.compile(r"\bLINA Worker\b"), "use `worker` instead of `LINA Worker`"),
    (re.compile(r"[—–]"), "avoid em/en dashes"),
)

_HEADING_RE = re.compile(r"^(#{1,6})\s+(.+?)\s*$")
_LINK_RE = re.compile(r"\[[^\]]+\]\(([^)\s]+)\)")
_EXTERNAL_RE = re.compile(r"[a-zA-Z][\w+.-]*:|//")
_INLINE_CODE_RE = re.compile(r"(`+).+?\1")
_EN_POINTER_RE = re.compile(r"^> Detailed docs:\s*(.+)$")
_KO_POINTER_RE = re.compile(r"^> 세부 문서:\s*(.+)$")
_ARCH_HEADER_RE = re.compile(r"^> Architecture:\s*(.+)$")
_PRIMARY_LINE_RE = re.compile(r"^- \*\*Primary:\*\*\s*(.+)$")


@dataclass(frozen=True)
class Heading:
    level: int
    title: str
    slug: str
    line_no: int


def github_slug(title: str) -> str:
    text = title.strip().lower()
    text = re.sub(r"`([^`]*)`", r"\1", text)
    cleaned = []
    for ch in text:
        if ch.isalnum() or ch in (" ", "-", "_"):
            cleaned.append(ch)
    return re.sub(r" ", "-", "".join(cleaned))


def extract_headings(text: str) -> list[Heading]:
    headings: list[Heading] = []
    seen: dict[str, int] = {}
    in_fence = False
    for idx, line in enumerate(text.splitlines(), 1):
        stripped = line.lstrip()
        if stripped.startswith(("```", "~~~")):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        match = _HEADING_RE.match(line)
        if not match:
            continue
        level = len(match.group(1))
        title = match.group(2).strip()
        base = github_slug(title)
        count = seen.get(base, 0)
        seen[base] = count + 1
        slug = base if count == 0 else f"{base}-{count}"
        headings.append(Heading(level=level, title=title, slug=slug, line_no=idx))
    return headings


def split_sections(text: str, headings: list[Heading]) -> list[tuple[Heading | None, list[str]]]:
    lines = text.splitlines()
    sub = [h for h in headings if h.level in (2, 3)]
    sections: list[tuple[Heading | None, list[str]]] = []
    intro_end = sub[0].line_no - 1 if sub else len(lines)
    sections.append((None, lines[:intro_end]))
    for i, heading in enumerate(sub):
        start = heading.line_no
        end = sub[i + 1].line_no - 1 if i + 1 < len(sub) else len(lines)
        sections.append((heading, lines[start:end]))
    return sections


def prose_lines(lines: list[str]) -> list[str]:
    prose: list[str] = []
    in_fence = False
    for line in lines:
        stripped = line.lstrip()
        if stripped.startswith(("```", "~~~")):
            in_fence = not in_fence
            continue
        if not in_fence:
            prose.append(line)
    return prose


def markdown_links(lines: list[str]) -> list[str]:
    prose = [_INLINE_CODE_RE.sub("code", line) for line in prose_lines(lines)]
    definitions: dict[str, str] = {}
    for line in prose:
        if match := re.match(r"^\s{0,3}\[([^]]+)\]:\s+(\S+)\s*$", line):
            definitions.setdefault(match[1].casefold(), match[2])
    targets: list[str] = []
    for line in prose:
        if definitions:
            line = re.sub(
                r"(\[[^]]+\])\[([^]]+)\]",
                lambda m: f"{m[1]}({definitions[m[2].casefold()]})" if m[2].casefold() in definitions else m[0],
                line,
            )
        targets.extend(_LINK_RE.findall(line))
    return targets


def relative_links(lines: list[str]) -> list[str]:
    return [target for target in markdown_links(lines) if not _EXTERNAL_RE.match(target)]


def resolve_target(root: Path, source_file: Path, raw_target: str) -> tuple[str | None, str | None, str | None]:
    path_part, _, anchor = raw_target.partition("#")
    anchor_val = anchor or None
    resolved = (source_file.parent / path_part).resolve() if path_part else source_file.resolve()
    root_resolved = root.resolve()
    try:
        rel = resolved.relative_to(root_resolved).as_posix()
    except ValueError:
        return None, anchor_val, f"link `{raw_target}` escapes repository root"
    if not resolved.exists():
        return rel, anchor_val, f"link `{raw_target}` resolves to missing path `{rel}`"
    return rel, anchor_val, None


def verify_anchor(
    root: Path,
    rel_path: str,
    anchor: str,
    heading_cache: dict[str, set[str]],
) -> str | None:
    if not rel_path.endswith(".md") or not (root / rel_path).is_file():
        return None
    if rel_path not in heading_cache:
        content = (root / rel_path).read_text(encoding="utf-8")
        heading_cache[rel_path] = {h.slug for h in extract_headings(content)}
    if anchor not in heading_cache[rel_path]:
        return f"anchor `#{anchor}` not found in `{rel_path}`"
    return None


def parse_arch_header(
    root: Path, doc_path: Path, lines: list[str], valid_slugs: set[str],
) -> tuple[set[str] | None, list[str]]:
    rel = doc_path.relative_to(root).as_posix()
    h1_idx = next((i for i, line in enumerate(lines) if line.startswith("# ")), None)
    if h1_idx is None:
        return None, [f"{rel}: missing H1 heading"]

    header_line: str | None = None
    for line in lines[h1_idx + 1 : h1_idx + 6]:
        if not line.strip():
            continue
        match = _ARCH_HEADER_RE.match(line)
        if match:
            header_line = match.group(1)
        break

    if header_line is None:
        return None, []

    errors: list[str] = []
    slugs: set[str] = set()
    targets = _LINK_RE.findall(header_line)
    if not targets:
        errors.append(f"{rel}: `> Architecture:` header contains no markdown links")
        return slugs, errors

    for target in targets:
        target_rel, anchor, err = resolve_target(root, doc_path, target)
        if err:
            errors.append(f"{rel}: {err}")
            continue
        if target_rel != ARCH_EN:
            errors.append(f"{rel}: `> Architecture:` link `{target}` must target `{ARCH_EN}`")
            continue
        if not anchor:
            errors.append(f"{rel}: `> Architecture:` link `{target}` must include a `#<section>` anchor")
            continue
        if anchor not in valid_slugs:
            errors.append(f"{rel}: `> Architecture:` anchor `#{anchor}` is not a mapped ARCHITECTURE.md section")
            continue
        slugs.add(anchor)
    return slugs, errors


def check_top_level_docs(root: Path) -> list[str]:
    errors: list[str] = []
    for name in TOP_LEVEL_PAIRS:
        en_path = root / f"docs/{name}.md"
        ko_path = root / f"docs/{name}.ko.md"
        if not (en_path.is_file() and ko_path.is_file()):
            continue
        en_levels = [h.level for h in extract_headings(en_path.read_text(encoding="utf-8"))]
        ko_levels = [h.level for h in extract_headings(ko_path.read_text(encoding="utf-8"))]
        if en_levels != ko_levels:
            errors.append(
                f"docs/{name}.md and docs/{name}.ko.md heading levels differ: EN={en_levels} vs KO={ko_levels}"
            )

    for rel in TOP_LEVEL_DOCS:
        doc_path = root / rel
        if not doc_path.is_file():
            continue
        in_fence = False
        is_arch = rel in ("docs/ARCHITECTURE.md", "docs/ARCHITECTURE.ko.md")
        for line_no, line in enumerate(doc_path.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith(("```", "~~~")):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            if is_arch and (m := _ARCH_FORBIDDEN_RE.search(line)):
                errors.append(f"{rel}:{line_no}: forbidden architecture phrasing `{m.group(0)}` (track gaps as issues)")
            for pattern, message in _TOP_LEVEL_HYGIENE_RULES:
                if pattern.search(line):
                    errors.append(f"{rel}:{line_no}: {message}")
    return errors


def check_repo(root: Path) -> list[str]:
    errors: list[str] = []
    heading_cache: dict[str, set[str]] = {}

    arch_en_path = root / ARCH_EN
    arch_ko_path = root / "docs/ARCHITECTURE.ko.md"
    map_path = root / "docs/README.md"

    for required in (arch_en_path, arch_ko_path, map_path):
        if not required.is_file():
            errors.append(f"missing required file: {required.relative_to(root).as_posix()}")
    if errors:
        return errors

    en_text = arch_en_path.read_text(encoding="utf-8")
    ko_text = arch_ko_path.read_text(encoding="utf-8")
    map_text = map_path.read_text(encoding="utf-8")

    en_headings = extract_headings(en_text)
    ko_headings = extract_headings(ko_text)
    map_headings = extract_headings(map_text)

    heading_cache[ARCH_EN] = {h.slug for h in en_headings}
    heading_cache["docs/README.md"] = {h.slug for h in map_headings}

    en_sections = split_sections(en_text, en_headings)
    ko_sections = split_sections(ko_text, ko_headings)

    en_count, ko_count = len(en_text.splitlines()), len(ko_text.splitlines())
    if en_count != ko_count:
        errors.append(f"ARCHITECTURE.md and ARCHITECTURE.ko.md differ in line count ({en_count} vs {ko_count})")
    if [(h.level, h.line_no) for h in en_headings] != [(h.level, h.line_no) for h in ko_headings]:
        errors.append("ARCHITECTURE.md and ARCHITECTURE.ko.md must match in heading levels and line numbers")
    if len(en_sections) != len(ko_sections):
        return errors

    def check_links(source: Path, label: str, targets: list[str]) -> None:
        for target in targets:
            rel, anchor, err = resolve_target(root, source, target)
            if not err and rel and anchor:
                err = verify_anchor(root, rel, anchor, heading_cache)
            if err:
                errors.append(f"{source.relative_to(root)} ({label}): {err}")

    mapped_slugs: set[str] = set()

    for (en_h, en_lines), (_, ko_lines) in zip(en_sections, ko_sections, strict=True):
        en_links = relative_links(en_lines)
        ko_links = relative_links(ko_lines)

        ko_norm = ["MANIFESTO.md" if t == "MANIFESTO.ko.md" else t for t in ko_links]
        section_label = "intro" if en_h is None else f"#{en_h.slug}"
        if en_links != ko_norm:
            errors.append(
                f"ARCHITECTURE.md and ARCHITECTURE.ko.md links differ in {section_label}: "
                f"EN={en_links} vs KO={ko_links}"
            )

        check_links(arch_en_path, section_label, en_links)
        check_links(arch_ko_path, section_label, ko_links)

        if en_h is None:
            if map_path.name not in en_links:
                errors.append("ARCHITECTURE.md intro must link to `docs/README.md`")
            continue

        exempt = en_h.slug in EXEMPT_SECTIONS
        if not exempt:
            mapped_slugs.add(en_h.slug)
        expected_target = f"{map_path.name}#{en_h.slug}"
        for src, lines, pattern in (
            (arch_en_path, en_lines, _EN_POINTER_RE),
            (arch_ko_path, ko_lines, _KO_POINTER_RE),
        ):
            pointers = [line for line in lines if pattern.match(line)]
            label = f"{src.name} #{en_h.slug}"
            if exempt:
                if pointers:
                    errors.append(f"{label}: exempt section must not carry a detailed docs pointer")
            elif len(pointers) != 1 or relative_links(pointers) != [expected_target]:
                errors.append(f"{label}: expected exactly one pointer linking `{expected_target}`")
            elif next(line for line in reversed(lines) if line.strip()) != pointers[0]:
                errors.append(f"{label}: the pointer must end the section")

    map_sections = split_sections(map_text, map_headings)
    map_primary: dict[str, set[str]] = {slug: set() for slug in mapped_slugs}
    seen_map_arch_slugs: set[str] = set()

    for map_h, map_lines in map_sections:
        sec_label = "intro" if map_h is None else f"#{map_h.slug}"
        check_links(map_path, sec_label, relative_links(map_lines))

        if map_h is None or map_h.slug in MAP_EXTRA_SECTIONS:
            continue
        if map_h.slug not in mapped_slugs:
            errors.append(
                f"docs/README.md: section `## {map_h.title}` (#{map_h.slug}) does not match any mapped ARCHITECTURE.md section"
            )
            continue

        seen_map_arch_slugs.add(map_h.slug)
        primary_lines = [m.group(1) for line in map_lines if (m := _PRIMARY_LINE_RE.match(line))]
        if len(primary_lines) != 1:
            errors.append(f"docs/README.md #{map_h.slug}: expected exactly one `- **Primary:**` line")
            continue
        primary_targets = markdown_links(primary_lines)
        if not primary_targets:
            errors.append(f"docs/README.md #{map_h.slug}: `- **Primary:**` lists no docs")
            continue
        for target in primary_targets:
            if _EXTERNAL_RE.match(target):
                continue
            rel, _, err = resolve_target(root, map_path, target)
            if err or rel is None:
                continue
            if rel in NON_ARCH_DOCS:
                errors.append(f"docs/README.md #{map_h.slug}: tool doc `{rel}` cannot be a Primary architecture doc")
                continue
            map_primary[map_h.slug].add(rel)

    for missing_slug in sorted(mapped_slugs - seen_map_arch_slugs):
        errors.append(f"docs/README.md: missing section for ARCHITECTURE.md `#{missing_slug}`")

    scanned_docs = {"docs/store.md", *COMPONENT_DOCS}
    for docs in map_primary.values():
        scanned_docs.update(docs)
    for pattern in ("docs/core/*.md", "docs/AGENT-ROLES*.md"):
        scanned_docs.update(path.relative_to(root).as_posix() for path in root.glob(pattern))
    for path in sorted((root / "docs" / "design").glob("*.md")):
        rel = path.relative_to(root).as_posix()
        if rel != "docs/design/README.md":
            scanned_docs.add(rel)

    for pattern in ("docs/WORKFLOWS*.md", "toolbox/LIBRARY-GUIDE*.md", "docs/development/*.md", "docs/operations/*.md"):
        for path in sorted(root.glob(pattern)):
            check_links(path, "body", relative_links(path.read_text(encoding="utf-8").splitlines()))
    for rel in EXTRA_LINK_CHECKED_DOCS:
        doc_path = root / rel
        if doc_path.is_file():
            check_links(doc_path, "body", relative_links(doc_path.read_text(encoding="utf-8").splitlines()))
    errors.extend(check_top_level_docs(root))
    errors.extend(check_root_readme(root))

    doc_backlinks: dict[str, set[str]] = {slug: set() for slug in mapped_slugs}
    for rel in sorted(scanned_docs):
        doc_path = root / rel
        if not doc_path.is_file():
            errors.append(f"mapped doc missing: {rel}")
            continue
        lines = doc_path.read_text(encoding="utf-8").splitlines()
        check_links(doc_path, "body", relative_links(lines))
        for line in prose_lines(lines):
            for path in re.findall(r"`((?:scripts|core/src)/[\w./-]+\.\w+)`", _LINK_RE.sub("", line)):
                if not (root / path).is_file():
                    errors.append(f"{rel}: missing file `{path}`. Update the path or link its external source.")
        slugs, doc_errors = parse_arch_header(root, doc_path, lines, mapped_slugs)
        errors.extend(doc_errors)
        if rel in NON_ARCH_DOCS:
            if slugs is not None:
                errors.append(f"{rel}: listed in NON_ARCH_DOCS and must not carry `> Architecture:`")
            continue
        if slugs is None:
            errors.append(
                f"{rel}: missing `> Architecture:` header below H1 (add it and register in docs/README.md, "
                "or list in NON_ARCH_DOCS if it is a dev/eval tool)"
            )
            continue
        for slug in slugs:
            doc_backlinks[slug].add(rel)

    for slug in sorted(mapped_slugs):
        only_in_map = sorted(map_primary[slug] - doc_backlinks[slug])
        only_in_doc = sorted(doc_backlinks[slug] - map_primary[slug])
        for rel in only_in_map:
            errors.append(
                f"docs/README.md #{slug} lists `{rel}` as Primary, but `{rel}` lacks `#{slug}` in `> Architecture:`"
            )
        for rel in only_in_doc:
            errors.append(
                f"`{rel}` declares `> Architecture: ...#{slug}`, but docs/README.md #{slug} does not list it as Primary"
            )

    return errors


def check_root_readme(root: Path) -> list[str]:
    readme = root / "README.md"
    if not readme.is_file():
        return []
    text = readme.read_text(encoding="utf-8")
    sections = split_sections(text, extract_headings(text))
    arch_lines = next((lines for h, lines in sections if h is not None and h.level == 2 and h.slug == "architecture"), None)
    if arch_lines is None:
        return ["README.md: missing `## Architecture` section"]
    errors: list[str] = []
    listed_paths: set[str] = set()
    for line in arch_lines:
        stripped = line.strip()
        if not stripped.startswith("|") or stripped.startswith("| ---"):
            continue
        cells = [cell.strip() for cell in stripped.strip("|").split("|")]
        if not cells or cells[0].lower() == "path":
            continue
        for raw in re.findall(r"`([^`]+)`", cells[0]):
            rel = raw.rstrip("/")
            if not rel:
                continue
            listed_paths.add(rel)
            if not (root / rel).exists():
                errors.append(f"README.md (## Architecture): listed path `{raw}` does not exist")
    graph_path = root / "contracts" / "module-graph.json"
    if graph_path.is_file():
        graph = json.loads(graph_path.read_text(encoding="utf-8"))
        for name, entry in sorted(graph.get("modules", {}).items()):
            mod_path = entry.get("path")
            if mod_path is not None and mod_path.rstrip("/") not in listed_paths:
                errors.append(
                    f"README.md (## Architecture): missing active module path `{mod_path}/` "
                    f"({name}) from contracts/module-graph.json"
                )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args()
    errors = check_repo(args.root)
    if errors:
        for err in errors:
            print(f"::error::{err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
