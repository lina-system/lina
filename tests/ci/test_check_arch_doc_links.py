"""Tests for scripts/ci/check_arch_doc_links.py."""

from __future__ import annotations

import re
from pathlib import Path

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
        _write(tmp, doc, f"# Component\n\n> Architecture: [Core domains]({root}docs/ARCHITECTURE.md#core-domains)\n")
        components.append(f"[{doc}](../{doc})")
    _write(tmp, "docs/MANIFESTO.md", "# Manifesto\n")
    _write(tmp, "docs/MANIFESTO.ko.md", "# 선언문\n")
    _write(
        tmp,
        "docs/ARCHITECTURE.md",
        "\n".join([
            "# Architecture",
            "",
            "Built on [Manifesto](MANIFESTO.md). Indexed in [docs/README.md](README.md).",
            "",
            "## Design principles",
            "",
            "### Structure and execution",
            "",
            "1. Principle.",
            "",
            "## Storage layout",
            "",
            "Stores.",
            "",
            "> Detailed docs: [docs/README.md#storage-layout](README.md#storage-layout)",
            "",
            "## Core domains",
            "",
            "Domains.",
            "",
            "> Detailed docs: [docs/README.md#core-domains](README.md#core-domains)",
            "",
        ]),
    )
    _write(
        tmp,
        "docs/ARCHITECTURE.ko.md",
        "\n".join([
            "# 아키텍처",
            "",
            "[선언문](MANIFESTO.ko.md) 토대. [docs/README.md](README.md)에 정리.",
            "",
            "## 설계 원칙",
            "",
            "### 구조와 실행",
            "",
            "1. 원칙.",
            "",
            "## 스토리지 구성",
            "",
            "저장소.",
            "",
            "> 세부 문서: [docs/README.md#storage-layout](README.md#storage-layout)",
            "",
            "## 코어 도메인",
            "",
            "도메인.",
            "",
            "> 세부 문서: [docs/README.md#core-domains](README.md#core-domains)",
            "",
        ]),
    )
    _write(
        tmp,
        "docs/README.md",
        "\n".join([
            "# Doc map",
            "",
            "## Storage layout",
            "",
            "- **Primary:** [docs/store.md](store.md)",
            "",
            "## Core domains",
            "",
            "- **Primary:** [docs/core/talk.md](core/talk.md), " + ", ".join(components),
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
        "# Store\n\n> Architecture: [Storage layout](ARCHITECTURE.md#storage-layout)\n",
    )
    _write(
        tmp,
        "docs/core/talk.md",
        "# Talk\n\n> Architecture: [Core domains](../ARCHITECTURE.md#core-domains)\n",
    )
    _write(tmp, "docs/core/browser.md", "# Browser\n\nTool doc.\n")


def test_real_repository_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_map_reaches_both_editions_and_the_delivery_process() -> None:
    index = ROOT / "docs/README.md"
    for entry in (ROOT / "AGENTS.md", ROOT / "README.md"):
        assert "docs/README.md" in mod.relative_links(entry.read_text(encoding="utf-8").splitlines())
    targets = mod.markdown_links(index.read_text(encoding="utf-8").splitlines())
    guides = ("MANIFESTO", "ARCHITECTURE", "AGENT-ROLES", "WORKFLOWS", "design/agent-roles-guide")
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


def test_workflow_links_resolve_from_their_own_directory(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "toolbox/LIBRARY-GUIDE.ko.md", "# Guide\n")
    _write(tmp_path, "docs/WORKFLOWS.ko.md", "[Guide](../toolbox/LIBRARY-GUIDE.ko.md)\n")
    assert mod.check_repo(tmp_path) == []
    _write(tmp_path, "docs/WORKFLOWS.ko.md", "[Guide](toolbox/LIBRARY-GUIDE.ko.md)\n")
    assert any("docs/WORKFLOWS.ko.md" in err and "LIBRARY-GUIDE.ko.md" in err for err in mod.check_repo(tmp_path))


def test_minimal_valid_repo_passes(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    assert mod.check_repo(tmp_path) == []


def test_missing_ko_pointer_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    ko = tmp_path / "docs/ARCHITECTURE.ko.md"
    ko.write_text(
        ko.read_text(encoding="utf-8").replace(
            "> 세부 문서: [docs/README.md#core-domains](README.md#core-domains)\n",
            "",
        ),
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert any("ARCHITECTURE.ko.md" in e and "core-domains" in e for e in errors)


def test_orphan_core_doc_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/core/orphan.md", "# Orphan\n\nNo architecture header.\n")
    errors = mod.check_repo(tmp_path)
    assert any("docs/core/orphan.md" in e and "missing `> Architecture:`" in e for e in errors)


def test_unidirectional_mismatch_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(
        tmp_path,
        "docs/core/talk.md",
        "# Talk\n\n> Architecture: [Core domains](../ARCHITECTURE.md#core-domains), "
        "[Storage layout](../ARCHITECTURE.md#storage-layout)\n",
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


def test_tool_doc_in_non_arch_cannot_declare_header(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(
        tmp_path,
        "docs/core/browser.md",
        "# Browser\n\n> Architecture: [Core domains](../ARCHITECTURE.md#core-domains)\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any("NON_ARCH_DOCS" in e for e in errors)


def test_pointer_must_end_each_section(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    names = ("ARCHITECTURE.md", "ARCHITECTURE.ko.md")
    for name in names:
        file = tmp_path / "docs" / name
        file.write_text(file.read_text() + "\nMore text.\n")
    errors = mod.check_repo(tmp_path)
    for name in names:
        assert any(name in e and "core-domains" in e and "end" in e for e in errors)


def test_translation_must_keep_line_count(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    ko = tmp_path / "docs/ARCHITECTURE.ko.md"
    ko.write_text(ko.read_text().replace("원칙.", "원칙.\n추가 내용."))
    assert any("line count" in e for e in mod.check_repo(tmp_path))


def test_translation_must_keep_heading_positions(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    ko = tmp_path / "docs/ARCHITECTURE.ko.md"
    ko.write_text(ko.read_text().replace("\n\n## 코어 도메인\n", "\n## 코어 도메인\n\n"))
    assert any("heading" in e for e in mod.check_repo(tmp_path))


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


def test_top_level_pair_heading_levels_must_match(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/WORKFLOWS.md", "# Workflows\n\n## One\n\n### Sub\n")
    _write(tmp_path, "docs/WORKFLOWS.ko.md", "# 워크플로\n\n## 하나\n\n## 둘\n")
    errors = mod.check_repo(tmp_path)
    assert any("WORKFLOWS" in e and "heading levels" in e for e in errors)


def test_architecture_forbids_not_yet_outside_code_fences(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    arch = tmp_path / "docs/ARCHITECTURE.md"
    arch.write_text(arch.read_text(encoding="utf-8").replace("Stores.", "Not yet built."), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("docs/ARCHITECTURE.md" in e and "Not yet" in e for e in errors)


def test_top_level_hygiene_rules_catch_retired_terms_and_dashes(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    _write(tmp_path, "docs/WORKFLOWS.ko.md", "# 워크플로\n\n하위 에이전트와 상시 업무를 쓴다.\n")
    _write(tmp_path, "docs/WORKFLOWS.md", "# Workflows\n\nA LINA Worker runs — always.\n")
    errors = mod.check_repo(tmp_path)
    assert any("서브에이전트" in e for e in errors)
    assert any("루틴" in e for e in errors)
    assert any("LINA Worker" in e for e in errors)
    assert any("em/en dashes" in e for e in errors)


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
