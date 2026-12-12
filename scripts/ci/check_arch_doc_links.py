#!/usr/bin/env python3
"""Verify ARCHITECTURE*.md <-> docs/README.md <-> detailed docs links and parity.

    python3 scripts/ci/check_arch_doc_links.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

EXEMPT_SECTIONS = frozenset({
    "design-principles",
    "structure-and-execution",
    "data-and-memory",
    "safety-and-boundaries",
    "library-and-extensions",
})

# Development and evaluation tools under docs/core/ that do not implement an architecture section.
NON_ARCH_DOCS = frozenset({
    "docs/core/mock.md",
    "docs/core/voice.md",
})

# Non-architecture sections allowed in docs/README.md.
MAP_EXTRA_SECTIONS = frozenset({
    "development-and-evaluation-tools",
    "operations-and-delivery",
})

_HEADING_RE = re.compile(r"^(#{1,6})\s+(.+?)\s*$")
_LINK_RE = re.compile(r"\[[^\]]+\]\(([^)\s]+)\)")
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
    """Compute a GitHub-flavored Markdown heading anchor slug for ASCII headings."""
    text = title.strip().lower()
    text = re.sub(r"`([^`]*)`", r"\1", text)
    cleaned = []
    for ch in text:
        if ch.isalnum() or ch in (" ", "-"):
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
    """Split markdown text into (heading, body_lines) for H2/H3 sections."""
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


def relative_links(lines: list[str]) -> list[str]:
    targets: list[str] = []
    in_fence = False
    for line in lines:
        stripped = line.lstrip()
        if stripped.startswith(("```", "~~~")):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        for target in _LINK_RE.findall(line):
            if target.startswith(("http://", "https://", "mailto:", "#")):
                continue
            targets.append(target)
    return targets


def resolve_target(root: Path, source_file: Path, raw_target: str) -> tuple[str | None, str | None, str | None]:
    """Resolve a relative markdown link to (repo_rel_path, anchor, error)."""
    path_part, _, anchor = raw_target.partition("#")
    anchor_val = anchor or None
    if not path_part:
        return None, anchor_val, f"empty path in link `{raw_target}`"
    resolved = (source_file.parent / path_part).resolve()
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
    if not rel_path.endswith(".md"):
        return None
    if rel_path not in heading_cache:
        content = (root / rel_path).read_text(encoding="utf-8")
        heading_cache[rel_path] = {h.slug for h in extract_headings(content)}
    if anchor not in heading_cache[rel_path]:
        return f"anchor `#{anchor}` not found in `{rel_path}`"
    return None


def parse_arch_header(root: Path, doc_path: Path, valid_slugs: set[str]) -> tuple[set[str] | None, list[str]]:
    """Read the `> Architecture:` header right below H1 in a mapped doc."""
    rel = doc_path.relative_to(root).as_posix()
    lines = doc_path.read_text(encoding="utf-8").splitlines()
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
        if target_rel != "ARCHITECTURE.md":
            errors.append(f"{rel}: `> Architecture:` link `{target}` must target `ARCHITECTURE.md`")
            continue
        if not anchor:
            errors.append(f"{rel}: `> Architecture:` link `{target}` must include a `#<section>` anchor")
            continue
        if anchor not in valid_slugs:
            errors.append(f"{rel}: `> Architecture:` anchor `#{anchor}` is not a mapped ARCHITECTURE.md section")
            continue
        slugs.add(anchor)
    return slugs, errors


def check_repo(root: Path) -> list[str]:
    errors: list[str] = []
    heading_cache: dict[str, set[str]] = {}

    arch_en_path = root / "ARCHITECTURE.md"
    arch_ko_path = root / "ARCHITECTURE.ko.md"
    map_path = root / "docs" / "README.md"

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

    heading_cache["ARCHITECTURE.md"] = {h.slug for h in en_headings}
    heading_cache["docs/README.md"] = {h.slug for h in map_headings}

    en_sections = split_sections(en_text, en_headings)
    ko_sections = split_sections(ko_text, ko_headings)

    # 1. Heading structure parity between EN and KO.
    en_sub = [h for h in en_headings if h.level in (2, 3)]
    ko_sub = [h for h in ko_headings if h.level in (2, 3)]
    if [h.level for h in en_sub] != [h.level for h in ko_sub]:
        errors.append(
            f"ARCHITECTURE.md ({len(en_sub)} H2/H3) and ARCHITECTURE.ko.md ({len(ko_sub)} H2/H3) "
            "differ in heading count or nesting levels"
        )
        return errors

    mapped_slugs: set[str] = set()

    # 2. Check EN/KO intro and every section's pointer line and link parity.
    for (en_h, en_lines), (ko_h, ko_lines) in zip(en_sections, ko_sections, strict=True):
        en_links = relative_links(en_lines)
        ko_links = relative_links(ko_lines)

        # Normalize MANIFESTO.ko.md -> MANIFESTO.md for parity comparison only.
        ko_norm = ["MANIFESTO.md" if t == "MANIFESTO.ko.md" else t for t in ko_links]
        section_label = "intro" if en_h is None else f"#{en_h.slug}"
        if en_links != ko_norm:
            errors.append(
                f"ARCHITECTURE.md and ARCHITECTURE.ko.md links differ in {section_label}: "
                f"EN={en_links} vs KO={ko_links}"
            )

        for src, targets in ((arch_en_path, en_links), (arch_ko_path, ko_links)):
            for target in targets:
                rel, anchor, err = resolve_target(root, src, target)
                if err:
                    errors.append(f"{src.name} ({section_label}): {err}")
                elif rel and anchor:
                    anchor_err = verify_anchor(root, rel, anchor, heading_cache)
                    if anchor_err:
                        errors.append(f"{src.name} ({section_label}): {anchor_err}")

        if en_h is None:
            if "docs/README.md" not in en_links:
                errors.append("ARCHITECTURE.md intro must link to `docs/README.md`")
            continue

        en_pointers = [m.group(1) for line in en_lines if (m := _EN_POINTER_RE.match(line))]
        ko_pointers = [m.group(1) for line in ko_lines if (m := _KO_POINTER_RE.match(line))]
        if en_h.slug in EXEMPT_SECTIONS:
            if en_pointers:
                errors.append(f"ARCHITECTURE.md #{en_h.slug}: exempt section must not carry `> Detailed docs:`")
            if ko_pointers:
                errors.append(f"ARCHITECTURE.ko.md #{en_h.slug}: exempt section must not carry `> 세부 문서:`")
            continue

        mapped_slugs.add(en_h.slug)
        expected_target = f"docs/README.md#{en_h.slug}"
        if len(en_pointers) != 1 or _LINK_RE.findall(en_pointers[0]) != [expected_target]:
            errors.append(
                f"ARCHITECTURE.md #{en_h.slug}: expected exactly one `> Detailed docs:` line linking `{expected_target}`"
            )
        if len(ko_pointers) != 1 or _LINK_RE.findall(ko_pointers[0]) != [expected_target]:
            errors.append(
                f"ARCHITECTURE.ko.md #{en_h.slug}: expected exactly one `> 세부 문서:` line linking `{expected_target}`"
            )

    # 3. Parse docs/README.md sections, validate all links, and collect Primary map.
    map_sections = split_sections(map_text, map_headings)
    map_primary: dict[str, set[str]] = {slug: set() for slug in mapped_slugs}
    seen_map_arch_slugs: set[str] = set()

    for map_h, map_lines in map_sections:
        sec_label = "intro" if map_h is None else f"#{map_h.slug}"
        for target in relative_links(map_lines):
            rel, anchor, err = resolve_target(root, map_path, target)
            if err:
                errors.append(f"docs/README.md ({sec_label}): {err}")
            elif rel and anchor:
                anchor_err = verify_anchor(root, rel, anchor, heading_cache)
                if anchor_err:
                    errors.append(f"docs/README.md ({sec_label}): {anchor_err}")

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
        primary_targets = _LINK_RE.findall(primary_lines[0])
        if not primary_targets:
            errors.append(f"docs/README.md #{map_h.slug}: `- **Primary:**` lists no docs")
            continue
        for target in primary_targets:
            rel, _, err = resolve_target(root, map_path, target)
            if err or rel is None:
                continue
            if rel in NON_ARCH_DOCS:
                errors.append(f"docs/README.md #{map_h.slug}: tool doc `{rel}` cannot be a Primary architecture doc")
                continue
            map_primary[map_h.slug].add(rel)

    for missing_slug in sorted(mapped_slugs - seen_map_arch_slugs):
        errors.append(f"docs/README.md: missing section for ARCHITECTURE.md `#{missing_slug}`")

    # 4. Scan docs requiring `> Architecture:` (all Primary docs + docs/core/*.md + docs/design/*.md + docs/store.md).
    scanned_docs: set[str] = set()
    for docs in map_primary.values():
        scanned_docs.update(docs)
    for path in sorted((root / "docs" / "core").glob("*.md")):
        scanned_docs.add(path.relative_to(root).as_posix())
    for path in sorted((root / "docs" / "design").glob("*.md")):
        rel = path.relative_to(root).as_posix()
        if rel != "docs/design/README.md":
            scanned_docs.add(rel)
    if (root / "docs" / "store.md").is_file():
        scanned_docs.add("docs/store.md")

    doc_backlinks: dict[str, set[str]] = {slug: set() for slug in mapped_slugs}
    for rel in sorted(scanned_docs):
        doc_path = root / rel
        if not doc_path.is_file():
            errors.append(f"mapped doc missing: {rel}")
            continue
        slugs, doc_errors = parse_arch_header(root, doc_path, mapped_slugs)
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

    # 5. Bidirectional consistency between docs/README.md Primary and `> Architecture:` headers.
    for slug in sorted(mapped_slugs):
        only_in_map = sorted(map_primary[slug] - doc_backlinks[slug])
        only_in_doc = sorted(doc_backlinks[slug] - map_primary[slug])
        for rel in only_in_map:
            errors.append(
                f"docs/README.md #{slug} lists `{rel}` as Primary, but `{rel}` lacks `#`{slug} in `> Architecture:`"
            )
        for rel in only_in_doc:
            errors.append(
                f"`{rel}` declares `> Architecture: ...#{slug}`, but docs/README.md #{slug} does not list it as Primary"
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
