"""Tests for scripts/ci/check_arch_doc_links.py."""

from __future__ import annotations

from pathlib import Path

from scripts.ci import check_arch_doc_links as mod

ROOT = Path(__file__).resolve().parents[2]


def _write(base: Path, rel: str, text: str) -> None:
    target = base / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")


def _make_valid_repo(tmp: Path) -> None:
    _write(tmp, "MANIFESTO.md", "# Manifesto\n")
    _write(tmp, "MANIFESTO.ko.md", "# 선언문\n")
    _write(
        tmp,
        "ARCHITECTURE.md",
        "\n".join([
            "# Architecture",
            "",
            "Built on [Manifesto](MANIFESTO.md). Indexed in [docs/README.md](docs/README.md).",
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
            "> Detailed docs: [docs/README.md#storage-layout](docs/README.md#storage-layout)",
            "",
            "## Core domains",
            "",
            "Domains.",
            "",
            "> Detailed docs: [docs/README.md#core-domains](docs/README.md#core-domains)",
            "",
        ]),
    )
    _write(
        tmp,
        "ARCHITECTURE.ko.md",
        "\n".join([
            "# 아키텍처",
            "",
            "[선언문](MANIFESTO.ko.md) 토대. [docs/README.md](docs/README.md)에 정리.",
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
            "> 세부 문서: [docs/README.md#storage-layout](docs/README.md#storage-layout)",
            "",
            "## 코어 도메인",
            "",
            "도메인.",
            "",
            "> 세부 문서: [docs/README.md#core-domains](docs/README.md#core-domains)",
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
            "- **Primary:** [docs/core/talk.md](core/talk.md)",
            "",
            "## Development and evaluation tools",
            "",
            "- [docs/core/mock.md](core/mock.md)",
            "",
        ]),
    )
    _write(
        tmp,
        "docs/store.md",
        "# Store\n\n> Architecture: [Storage layout](../ARCHITECTURE.md#storage-layout)\n",
    )
    _write(
        tmp,
        "docs/core/talk.md",
        "# Talk\n\n> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)\n",
    )
    _write(tmp, "docs/core/mock.md", "# Mock\n\nTool doc.\n")


def test_real_repository_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_minimal_valid_repo_passes(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    assert mod.check_repo(tmp_path) == []


def test_missing_ko_pointer_fails(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    ko = tmp_path / "ARCHITECTURE.ko.md"
    ko.write_text(
        ko.read_text(encoding="utf-8").replace(
            "> 세부 문서: [docs/README.md#core-domains](docs/README.md#core-domains)\n",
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
        "# Talk\n\n> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains), "
        "[Storage layout](../../ARCHITECTURE.md#storage-layout)\n",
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
        "docs/core/mock.md",
        "# Mock\n\n> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)\n",
    )
    errors = mod.check_repo(tmp_path)
    assert any("NON_ARCH_DOCS" in e for e in errors)
