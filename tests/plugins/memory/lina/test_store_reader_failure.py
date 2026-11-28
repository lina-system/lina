"""A broken default is visible to the operator and to memory search."""

import logging
import sys
from types import SimpleNamespace

import pytest

from hermes_state_store import MemoryRow, MessageStore, PartRow
from plugins.memory.lina import store_reader
from plugins.memory.lina.search import MemorySearch, Readers


@pytest.mark.parametrize("binary", [None, sys.executable], ids=["missing", "exits-without-response"])
def test_reader_failure_is_visible_without_substitution(binary, monkeypatch, caplog):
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
