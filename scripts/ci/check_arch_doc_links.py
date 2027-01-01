#!/usr/bin/env python3
"""Verify the top-level document pairs, docs/README.md <-> detailed docs links, and local links in docs/.

    python3 scripts/ci/check_arch_doc_links.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path

MAP = "docs/README.md"

COMPONENT_DOCS = frozenset({
    "agents/README.md",
    "apps/README.md",
    "apps/native/README.md",
    "contracts/README.md",
    "core/README.md",
    "services/README.md",
    "services/helper/macos/README.md",
})

TOOL_DOCS = frozenset({
    "docs/core/browser.md",
    "docs/core/grade.md",
})

MAP_EXTRA_SECTIONS = frozenset({
    "development-and-evaluation-tools",
    "operations-and-delivery",
})

TOP_LEVEL_PAIRS = ("MANIFESTO", "AGENT-ROLES")
# Release notes keep the links of their time.
UNCHECKED_DOCS = "docs/releases/"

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
_MAP_HEADER_RE = re.compile(r"^> Documentation map:\s*(.+)$")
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


def parse_map_header(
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
        match = _MAP_HEADER_RE.match(line)
        if match:
            header_line = match.group(1)
        break

    if header_line is None:
        return None, []

    errors: list[str] = []
    slugs: set[str] = set()
    targets = _LINK_RE.findall(header_line)
    if not targets:
        errors.append(f"{rel}: `> Documentation map:` header contains no markdown links")
        return slugs, errors

    for target in targets:
        target_rel, anchor, err = resolve_target(root, doc_path, target)
        if err:
            errors.append(f"{rel}: {err}")
            continue
        if target_rel != MAP:
            errors.append(f"{rel}: `> Documentation map:` link `{target}` must target `{MAP}`")
            continue
        if not anchor:
            errors.append(f"{rel}: `> Documentation map:` link `{target}` must include a `#<section>` anchor")
            continue
        if anchor not in valid_slugs:
            errors.append(f"{rel}: `> Documentation map:` anchor `#{anchor}` is not a mapped docs/README.md section")
            continue
        slugs.add(anchor)
    return slugs, errors


def _edition_links(lines: list[str]) -> list[str]:
    """Links without what a translation changes: the edition suffix and the anchor of a translated heading."""
    return sorted(target.partition("#")[0].replace(".ko.md", ".md") for target in markdown_links(lines))


def check_top_level_docs(root: Path) -> list[str]:
    errors: list[str] = []
    for name in TOP_LEVEL_PAIRS:
        pair = f"docs/{name}.md and docs/{name}.ko.md"
        en_text, ko_text = ((root / f"docs/{name}{suffix}").read_text(encoding="utf-8") for suffix in (".md", ".ko.md"))
        en_count, ko_count = len(en_text.splitlines()), len(ko_text.splitlines())
        if en_count != ko_count:
            errors.append(f"{pair} differ in line count ({en_count} vs {ko_count})")
        en_headings, ko_headings = extract_headings(en_text), extract_headings(ko_text)
        if [(h.level, h.line_no) for h in en_headings] != [(h.level, h.line_no) for h in ko_headings]:
            errors.append(f"{pair} must match in heading levels and line numbers")
        else:
            sections = zip(split_sections(en_text, en_headings), split_sections(ko_text, ko_headings), strict=True)
            for (heading, en_lines), (_, ko_lines) in sections:
                if (en_links := _edition_links(en_lines)) != (ko_links := _edition_links(ko_lines)):
                    label = "intro" if heading is None else f"#{heading.slug}"
                    errors.append(f"{pair} links differ in {label}: EN={en_links} vs KO={ko_links}")

        for suffix, text in ((".md", en_text), (".ko.md", ko_text)):
            in_fence = False
            for line_no, line in enumerate(text.splitlines(), 1):
                if line.lstrip().startswith(("```", "~~~")):
                    in_fence = not in_fence
                    continue
                if in_fence:
                    continue
                for pattern, message in _TOP_LEVEL_HYGIENE_RULES:
                    if pattern.search(line):
                        errors.append(f"docs/{name}{suffix}:{line_no}: {message}")
    return errors


def check_repo(root: Path) -> list[str]:
    errors: list[str] = []
    map_path = root / MAP
    top_level = [f"docs/{name}{suffix}" for name in TOP_LEVEL_PAIRS for suffix in (".md", ".ko.md")]
    for required in (MAP, *top_level):
        if not (root / required).is_file():
            errors.append(f"missing required file: {required}")
    if errors:
        return errors

    map_text = map_path.read_text(encoding="utf-8")
    map_sections = split_sections(map_text, extract_headings(map_text))
    map_targets = {resolve_target(root, map_path, target)[0] for target in relative_links(map_sections[0][1])}
    for rel in top_level:
        if rel not in map_targets:
            errors.append(f"{MAP}: the intro must link to `{rel}`")

    map_primary: dict[str, set[str]] = {}
    for map_h, map_lines in map_sections:
        if map_h is None or map_h.slug in MAP_EXTRA_SECTIONS:
            continue
        map_primary[map_h.slug] = set()
        primary_lines = [m.group(1) for line in map_lines if (m := _PRIMARY_LINE_RE.match(line))]
        if len(primary_lines) != 1:
            errors.append(f"{MAP} #{map_h.slug}: expected exactly one `- **Primary:**` line")
            continue
        primary_targets = markdown_links(primary_lines)
        if not primary_targets:
            errors.append(f"{MAP} #{map_h.slug}: `- **Primary:**` lists no docs")
            continue
        for target in primary_targets:
            if _EXTERNAL_RE.match(target):
                continue
            rel, _, err = resolve_target(root, map_path, target)
            if err or rel is None:
                continue
            if rel in TOOL_DOCS:
                errors.append(f"{MAP} #{map_h.slug}: tool doc `{rel}` cannot be a Primary doc")
                continue
            map_primary[map_h.slug].add(rel)

    mapped_docs = {"docs/store.md", *COMPONENT_DOCS}
    for docs in map_primary.values():
        mapped_docs.update(docs)
    for pattern in ("docs/core/*.md", "docs/AGENT-ROLES*.md", "docs/design/*.md"):
        mapped_docs.update(path.relative_to(root).as_posix() for path in root.glob(pattern))
    mapped_docs.discard("docs/design/README.md")

    linked_docs = {path.relative_to(root).as_posix() for path in root.glob("docs/**/*.md")}
    linked_docs = {rel for rel in linked_docs if not rel.startswith(UNCHECKED_DOCS)}
    if (root / "README.md").is_file():
        linked_docs.add("README.md")

    heading_cache: dict[str, set[str]] = {}
    for rel in sorted(linked_docs | mapped_docs):
        doc_path = root / rel
        if not doc_path.is_file():
            continue
        for target in relative_links(doc_path.read_text(encoding="utf-8").splitlines()):
            target_rel, anchor, err = resolve_target(root, doc_path, target)
            if not err and target_rel and anchor:
                err = verify_anchor(root, target_rel, anchor, heading_cache)
            if err:
                errors.append(f"{rel}: {err}")

    errors.extend(check_top_level_docs(root))
    errors.extend(check_root_readme(root))

    doc_backlinks: dict[str, set[str]] = {slug: set() for slug in map_primary}
    for rel in sorted(mapped_docs):
        doc_path = root / rel
        if not doc_path.is_file():
            errors.append(f"mapped doc missing: {rel}")
            continue
        lines = doc_path.read_text(encoding="utf-8").splitlines()
        for line in prose_lines(lines):
            for path in re.findall(r"`((?:scripts|core/src)/[\w./-]+\.\w+)`", _LINK_RE.sub("", line)):
                if not (root / path).is_file():
                    errors.append(f"{rel}: missing file `{path}`. Update the path or link its external source.")
        slugs, doc_errors = parse_map_header(root, doc_path, lines, set(map_primary))
        errors.extend(doc_errors)
        if rel in TOOL_DOCS:
            if slugs is not None:
                errors.append(f"{rel}: listed in TOOL_DOCS and must not carry `> Documentation map:`")
            continue
        if slugs is None:
            errors.append(
                f"{rel}: missing `> Documentation map:` header below H1 (add it and register in {MAP}, "
                "or list in TOOL_DOCS if it is a dev/eval tool)"
            )
            continue
        for slug in slugs:
            doc_backlinks[slug].add(rel)

    for slug, primary in sorted(map_primary.items()):
        for rel in sorted(primary - doc_backlinks[slug]):
            errors.append(f"{MAP} #{slug} lists `{rel}` as Primary, but `{rel}` lacks `#{slug}` in `> Documentation map:`")
        for rel in sorted(doc_backlinks[slug] - primary):
            errors.append(f"`{rel}` declares `> Documentation map: ...#{slug}`, but {MAP} #{slug} does not list it as Primary")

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
