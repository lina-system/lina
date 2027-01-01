"""Tests for scripts/ci/check_arch_doc_links.py."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from scripts.ci import check_arch_doc_links as mod

ROOT = Path(__file__).resolve().parents[2]


def _write(base: Path, rel: str, text: str) -> None:
    target = base / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")


def _make_valid_repo(tmp: Path) -> None:
    components = []
    for folder in ("agents", "apps", "apps/native", "cognition-engine", "contracts", "core", "agent-runtime", "toolbox", "services", "services/helper/macos", "storage"):
        doc = f"{folder}/README.md"
        root = "../" * len(Path(folder).parts)
        _write(tmp, doc, f"# Component\n\n> Documentation map: [Core domains]({root}docs/README.md#core-domains)\n")
        components.append(f"[{doc}](../{doc})")
    _write(tmp, "docs/MANIFESTO.md", "# Manifesto\n\n[Map](README.md)\n\n## Why\n\nReason.\n")
    _write(tmp, "docs/MANIFESTO.ko.md", "# 선언문\n\n[지도](README.md)\n\n## 이유\n\n까닭.\n")
    header = "> Documentation map: [Core domains](README.md#core-domains)"
    _write(tmp, "docs/AGENT-ROLES.md", f"# Agent roles\n\n{header}\n\n[한국어](AGENT-ROLES.ko.md)\n")
    _write(tmp, "docs/AGENT-ROLES.ko.md", f"# 에이전트 역할\n\n{header}\n\n[English](AGENT-ROLES.md)\n")
    _write(
        tmp,
        "docs/README.md",
        "\n".join([
            "# Doc map",
            "",
            "[Manifesto](MANIFESTO.md) [선언문](MANIFESTO.ko.md) [Roles](AGENT-ROLES.md) [역할](AGENT-ROLES.ko.md)",
            "",
            "## Storage layout",
            "",
            "- **Primary:** [docs/store.md](store.md)",
            "",
            "## Core domains",
            "",
            "- **Primary:** [docs/core/talk.md](core/talk.md), [Roles](AGENT-ROLES.md), [역할](AGENT-ROLES.ko.md), " + ", ".join(components),
            "",
            "## Development and evaluation tools",
            "",
            "- [docs/core/browser.md](core/browser.md)",
            "",
        ]),
    )
    _write(
        tmp,
        "docs/store.md",
        "# Store\n\n> Documentation map: [Storage layout](README.md#storage-layout)\n",
    )
    _write(
        tmp,
        "docs/core/talk.md",
        "# Talk\n\n> Documentation map: [Core domains](../README.md#core-domains)\n",
    )
    _write(tmp, "docs/core/browser.md", "# Browser\n\nTool doc.\n")


def test_real_repository_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_map_reaches_both_editions_and_the_delivery_process() -> None:
    index = ROOT / "docs/README.md"
    for entry in (ROOT / "AGENTS.md", ROOT / "README.md"):
        assert "docs/README.md" in mod.relative_links(entry.read_text(encoding="utf-8").splitlines())
    targets = mod.markdown_links(index.read_text(encoding="utf-8").splitlines())
    guides = ("MANIFESTO", "AGENT-ROLES", "design/agent-roles-guide")
    for guide in guides:
        assert f"{guide}.md" in targets
        assert f"{guide}.ko.md" in targets
    assert "development/delivery.md" in targets
    psyche = {
        match[1] for target in targets
        if (match := re.fullmatch(r"https://github\.com/thisisjun786/psyche/blob/[0-9a-f]{40}/(.+)", target))
    }
    assert {"toolbox/LIBRARY-GUIDE.md", "toolbox/LIBRARY-GUIDE.ko.md"} <= psyche
    for component in ("agent-runtime", "cognition-engine", "storage", "toolbox"):
        assert f"{component}/README.md" in psyche
    for page in (
        "README", "crypto", "engine", "events", "feed", "learn", "mcp", "mock", "model-uses",
        "ontology", "pages", "permissions", "secrets", "storage", "talk", "voice", "world",
    ):
        assert f"docs/core/{page}.md" in psyche


def test_only_used_guide_references_count_as_links() -> None:
    assert mod.markdown_links([
        "[English][guide]",
        "`[Example][guide-ko]`",
        "```md",
        "[Example][guide-ko]",
        "```",
        "[guide]: https://example.org/guide.md",
        "[guide-ko]: https://example.org/guide.ko.md",
    ]) == ["https://example.org/guide.md"]


def test_every_doc_link_resolves_from_its_own_directory(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/decisions/0001-a.md", "# A\n\n[Map](../README.md#core-domains)\n")
    _write(tmp_path, "docs/releases/v1.md", "# v1\n\n[Removed since](../ARCHITECTURE.md)\n")
    assert mod.check_repo(tmp_path) == []
    _write(tmp_path, "docs/decisions/0001-a.md", "# A\n\n[Gone](../ARCHITECTURE.md#core)\n")
    assert any("docs/decisions/0001-a.md" in e and "ARCHITECTURE.md" in e for e in mod.check_repo(tmp_path))


def test_minimal_valid_repo_passes(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    assert mod.check_repo(tmp_path) == []


@pytest.mark.parametrize("name", ["MANIFESTO.md", "MANIFESTO.ko.md", "AGENT-ROLES.md", "AGENT-ROLES.ko.md"])
def test_each_top_level_edition_must_exist_and_be_in_the_map(tmp_path: Path, name: str) -> None:
    _make_valid_repo(tmp_path)
    index = tmp_path / "docs/README.md"
    intro, rest = index.read_text(encoding="utf-8").split("\n## ", 1)
    index.write_text(intro.replace(f"({name})", "(store.md)") + "\n## " + rest, encoding="utf-8")
    assert any("intro must link" in e and name in e for e in mod.check_repo(tmp_path))
    (tmp_path / "docs" / name).unlink()
    assert mod.check_repo(tmp_path) == [f"missing required file: docs/{name}"]


def test_orphan_core_doc_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/core/orphan.md", "# Orphan\n\nNo map header.\n")
    errors = mod.check_repo(tmp_path)
    assert any("docs/core/orphan.md" in e and "missing `> Documentation map:`" in e for e in errors)


def test_unidirectional_mismatch_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(
        tmp_path,
        "docs/core/talk.md",
        "# Talk\n\n> Documentation map: [Core domains](../README.md#core-domains), "
        "[Storage layout](../README.md#storage-layout)\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any("docs/core/talk.md" in e and "storage-layout" in e for e in errors)


def test_broken_supplementary_anchor_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    readme = tmp_path / "docs" / "README.md"
    readme.write_text(
        readme.read_text(encoding="utf-8") + "\n- **Supplementary:** [docs/store.md#no-such](store.md#no-such)\n",
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert any("no-such" in e for e in errors)


def test_tool_doc_cannot_declare_header(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(
        tmp_path,
        "docs/core/browser.md",
        "# Browser\n\n> Documentation map: [Core domains](../README.md#core-domains)\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any("TOOL_DOCS" in e for e in errors)


@pytest.mark.parametrize(
    "old,new,message",
    [
        ("까닭.", "까닭.\n추가 내용.", "line count"),
        ("\n\n## 이유\n", "\n## 이유\n\n", "heading levels and line numbers"),
        ("[지도](README.md)", "지도", "links differ in intro"),
    ],
    ids=["line count", "heading position", "links"],
)
def test_translation_must_mirror_the_english_edition(tmp_path: Path, old: str, new: str, message: str) -> None:
    _make_valid_repo(tmp_path)
    ko = tmp_path / "docs/MANIFESTO.ko.md"
    text = ko.read_text(encoding="utf-8")
    assert old in text
    ko.write_text(text.replace(old, new), encoding="utf-8")
    assert any("MANIFESTO" in e and message in e for e in mod.check_repo(tmp_path))


def test_unlisted_component_cannot_disappear_from_the_map(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    index = tmp_path / "docs/README.md"
    index.write_text(index.read_text().replace(", [apps/native/README.md](../apps/native/README.md)", ""))
    assert any("apps/native/README.md" in e and "Primary" in e for e in mod.check_repo(tmp_path))


def test_mapped_doc_body_links_resolve(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    doc = tmp_path / "docs/core/talk.md"
    doc.write_text(doc.read_text() + "\n[`Missing`](absent.md) [Section](../store.md#gone) [Local](#wrong)\n")
    errors = mod.check_repo(tmp_path)
    for target in ("absent.md", "#gone", "#wrong"):
        assert any("docs/core/talk.md" in e and target in e for e in errors)


def test_mapped_doc_file_paths_resolve_from_repo_root(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    doc = tmp_path / "docs/store.md"
    doc.write_text(
        doc.read_text() + "\nRun `scripts/ci/check_schema.py` for `core/src/schema.rs`.\n"
        "[`core/src/remote.rs`](https://example.org/remote.rs)\n"
        "[`scripts/ci/remote.py`](https://example.org/remote.py)\n"
        "```md\n`scripts/example.sh`\n```\n"
    )
    errors = mod.check_repo(tmp_path)
    for path in ("scripts/ci/check_schema.py", "core/src/schema.rs"):
        assert any("docs/store.md" in err and path in err for err in errors)
    _write(tmp_path, "scripts/ci/check_schema.py", "")
    _write(tmp_path, "core/src/schema.rs", "")
    assert mod.check_repo(tmp_path) == []


def test_doc_examples_and_external_urls_are_not_files(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    doc = tmp_path / "docs/core/talk.md"
    doc.write_text(
        doc.read_text() + "\n[Here](#talk) [Web](https://example.org) `[Example](demo.md)`\n"
        "\n```md\n[Example](missing.md)\n```\n"
    )
    assert mod.check_repo(tmp_path) == []


def test_extra_readmes_body_links_are_checked(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/api/README.md", "# API\n\n[Missing](../README.md#gone)\n")
    _write(tmp_path, "docs/design/README.md", "# Design\n\n[Also missing](../README.md#absent)\n")
    errors = mod.check_repo(tmp_path)
    assert any("docs/api/README.md" in e and "#gone" in e for e in errors)
    assert any("docs/design/README.md" in e and "#absent" in e for e in errors)


def test_top_level_hygiene_rules_catch_retired_terms_and_dashes(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    for name, text in (("AGENT-ROLES.ko.md", "하위 에이전트와 상시 업무를 쓴다."), ("AGENT-ROLES.md", "A LINA Worker runs — always.")):
        doc = tmp_path / "docs" / name
        doc.write_text(doc.read_text(encoding="utf-8") + f"\n{text}\n", encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    for expected in ("서브에이전트", "루틴", "LINA Worker", "em/en dashes"):
        assert any(expected in e for e in errors)


def test_root_readme_rejects_missing_directory_row(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(
        tmp_path,
        "README.md",
        "# LINA\n\n## Architecture\n\n| Path | What lives here |\n| --- | --- |\n| `crates/` | old |\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any("README.md (## Architecture): listed path `crates/` does not exist" in e for e in errors), errors


def test_root_readme_requires_every_active_module_path(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    (tmp_path / "core").mkdir(exist_ok=True)
    _write(
        tmp_path,
        "contracts/module-graph.json",
        '{"modules": {"core": {"path": "core"}, "storage": {"path": "storage"}}}\n',
    )
    _write(
        tmp_path,
        "README.md",
        "# LINA\n\n## Architecture\n\n| Path | What lives here |\n| --- | --- |\n| `core/` | server |\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any(
        "README.md (## Architecture): missing active module path `storage/` (storage) from contracts/module-graph.json" in e
        for e in errors
    ), errors
