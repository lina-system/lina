"""lina#1032: the Python brain commands on a store the core also writes. The core indexes the brain repository's pages
with no imported root (``brain.index``) and keeps a person's page as rows only (``brain.person_page``: no file, no
content hash, and it may be private to one agent). Each test makes those rows through the migration's own functions as
the store owner, then drives the real command or reader on the test Postgres. The wiki and the model are those of
test_brain_dream.py."""

from __future__ import annotations

import json
from pathlib import Path

import psycopg

from hermes_cli.brain.resolver import DEFAULT_MAPPING, mapping_from
from hermes_cli.brain.scan import scan
from hermes_cli.brain.search import BrainReader
from tests.hermes_cli.test_brain_dream import FakeModel, _brain, _config, _wiki

INDEXED = {"slug": "mixing", "path": "concepts/mixing.md", "type": None, "title": "Mixing",
           "compiled": "Mixing as the brain repository has it.", "sha256": "c" * 64, "lines": []}


def _as_owner(memory_store, sql: str, *params) -> list[tuple]:
    with psycopg.connect(memory_store.superuser_dsn()) as conn:
        return conn.execute(sql, params).fetchall()


def _index(memory_store, *pages: dict) -> None:
    _as_owner(memory_store, "SELECT brain.index('h1', %s::jsonb)", json.dumps(list(pages)))


def _person_page(memory_store) -> str:
    return _as_owner(memory_store, "SELECT brain.person_page('owner', false)")[0][0]


def _slugs(memory_store, sql: str) -> set[str]:
    return {slug for (slug,) in _as_owner(memory_store, sql)}


def _wiki_slugs(root: Path) -> set[str]:
    return set(scan(root, mapping_from(DEFAULT_MAPPING)).pages)


def test_import_skips_the_slug_the_core_indexed_and_imports_the_rest(_memory_store, tmp_path, capsys):
    root = _wiki(tmp_path / "wiki")
    _index(_memory_store, INDEXED)

    report = json.loads(_brain(capsys, "import", "--json", str(root)))

    assert {"path": "concepts/mixing.md", "reason": "slug used by another imported directory"} in (
        report["skipped_files"])
    assert "mixing" in _wiki_slugs(root)
    assert _slugs(_memory_store, "SELECT slug FROM brain.pages WHERE root_id IS NOT NULL") == (
        _wiki_slugs(root) - {"mixing"})
    assert _as_owner(_memory_store, "SELECT root_id, content_sha256 FROM brain.pages WHERE slug = 'mixing'") == [
        (None, INDEXED["sha256"])]


def test_the_reader_opens_a_page_the_core_indexed(_memory_store):
    _index(_memory_store, INDEXED)

    def as_agent():
        conn = psycopg.connect(_memory_store.app_dsn(), autocommit=True)
        conn.execute("SELECT set_config('lina.agent_id', 'agent-1', false)")
        return conn
    reader = BrainReader(as_agent)
    try:
        page = reader.page("mixing")
    finally:
        reader.close()

    assert (page["slug"], page["path"], page["root"], page["text"]) == (
        "mixing", "concepts/mixing.md", None, INDEXED["compiled"])


def test_search_index_writes_the_wiki_pages_and_nothing_for_a_person_page(_memory_store, tmp_path, capsys):
    root = _wiki(tmp_path / "wiki")
    _brain(capsys, "import", str(root))
    person = _person_page(_memory_store)

    report = json.loads(_brain(capsys, "search-index", "--json"))

    indexed = _slugs(_memory_store, "SELECT slug FROM brain.search_docs UNION SELECT slug FROM brain.search_terms")
    assert report["pages"] == len(_wiki_slugs(root))
    assert indexed == _wiki_slugs(root) and person not in indexed


def test_the_atoms_phase_reads_the_wiki_pages_and_not_a_person_page(_memory_store, tmp_path, capsys, monkeypatch):
    from hermes_cli.brain.dream import model
    root = _wiki(tmp_path / "wiki")
    _config(tmp_path)
    _brain(capsys, "import", str(root))
    person = _person_page(_memory_store)
    monkeypatch.setattr(model, "aux_complete", FakeModel())

    atoms = json.loads(_brain(capsys, "dream", "--phase", "atoms", "--json"))["phases"]["atoms"]

    cited = _slugs(_memory_store, "SELECT page_slug FROM brain.atoms")
    assert atoms["answered"] == atoms["calls"] == len(_wiki_slugs(root))
    assert cited == _wiki_slugs(root) and person not in cited
    assert _slugs(_memory_store, "SELECT slug FROM brain.dream_pages_seen") == _wiki_slugs(root)
