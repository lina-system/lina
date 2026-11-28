"""Memory search selects an available default and reports an unusable Rust reader."""

import logging
import sys
from types import SimpleNamespace

import pytest

from hermes_cli.config import save_config
from hermes_state_store import MemoryRow, MessageStore, PartRow
from plugins.memory.lina import store_reader
from plugins.memory.lina.search import MemorySearch, Readers


@pytest.mark.parametrize("binary", [None, sys.executable], ids=["missing", "exits-without-response"])
def test_reader_failure_is_visible_without_substitution(binary, monkeypatch, caplog):
    if binary is None:
        save_config({"memory": {"store_reader": "rust"}}, strip_defaults=False, merge_existing=True)
    # The Python executable exits when asked to open the non-existent script "serve".
    monkeypatch.setattr(store_reader, "resolve_binary", lambda: binary)
    monkeypatch.setattr(store_reader, "_client", store_reader._Client())
    store = MessageStore("synthetic", dsn="unused-connection-marker")
    note = PartRow(11, "parent", "note", "gateway", None, None, None, "needle in a note")
    vector = MemoryRow(12, "related", "agent", "user", None, None, None, None, None,
                       "a related message", False, "owner")
    monkeypatch.setattr(store, "search_parts", lambda *args, **kwargs: [note])
    monkeypatch.setattr(store, "has_memory_vectors", lambda **kwargs: True)
    monkeypatch.setattr(store, "search_memory_vectors",
                        lambda *args, speakers, **kwargs: [vector] if "owner" in speakers else [])
    embedder = SimpleNamespace(model="fixture", embed_one=lambda query: [1.0])
    search = MemorySearch(Readers(store=lambda: store, embedder=lambda: embedder))
    with caplog.at_level(logging.WARNING):
        for _ in range(2):
            result = search.search("needle", sources=["agent"])
            assert {hit["ref"] for hit in result["results"]} == {"note:11", "msg:related"}
            assert [entry["source"] for entry in result["skipped"]] == ["agent"]
        status = store_reader.status()
    assert status["backend"] == "rust"
    assert not status["ok"]
    assert status["reason"] in result["skipped"][0]["reason"]
    warnings = [record for record in caplog.records if record.name == store_reader.__name__]
    assert len(warnings) == 1
    assert "unused-connection-marker" not in str((status, result, caplog.text))


def test_unset_reader_without_binary_returns_python_lexical_hits(tmp_path, monkeypatch, caplog):
    monkeypatch.setenv("PATH", str(tmp_path))
    monkeypatch.setattr(store_reader, "_client", store_reader._Client())
    store = MessageStore("synthetic", dsn="unused-connection-marker")
    row = MemoryRow(13, "lexical", "agent", "user", None, None, None, None, None,
                    "needle in a message", False, "owner")
    monkeypatch.setattr(store, "search_memory", lambda *args, **kwargs: [row])
    search = MemorySearch(Readers(store=lambda: store))

    with caplog.at_level(logging.WARNING, logger=store_reader.__name__):
        for _ in range(2):
            result = search.search("needle", sources=["agent"], speakers=["owner"])
            assert [hit["ref"] for hit in result["results"]] == ["msg:lexical"]
            assert result["skipped"] == []
    warnings = [r.getMessage() for r in caplog.records if r.name == store_reader.__name__]
    assert len(warnings) == 1
    assert "python" in warnings[0].lower()
