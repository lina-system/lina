"""Memory search selects an available default and reports an unusable Rust reader."""

import importlib.util
import json
import logging
import os
import shutil
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from hermes_cli.config import save_config
from hermes_state_store import MemoryRow, MessageStore, PartRow
from plugins.memory import lina
from plugins.memory.lina import store_reader as checkout_reader
from plugins.memory.lina.search import MemorySearch, Readers, handle_tool_call


@pytest.fixture
def store_reader(tmp_path, monkeypatch):
    # Load a fresh installation that has neither a built checkout reader nor
    # warning state from an earlier test in this pytest process.
    location = tmp_path / "installation/plugins/memory/lina/store_reader.py"
    location.parent.mkdir(parents=True)
    shutil.copyfile(checkout_reader.__file__, location)
    spec = importlib.util.spec_from_file_location(checkout_reader.__name__, location)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setattr(lina, "store_reader", module)
    monkeypatch.setenv("PATH", str(tmp_path))
    yield module
    module.close()


@pytest.mark.parametrize("binary", ["missing", "exits-without-response"])
def test_reader_failure_is_visible_without_substitution(binary, tmp_path, store_reader, monkeypatch, caplog):
    if binary == "missing":
        save_config({"memory": {"store_reader": "rust"}}, strip_defaults=False, merge_existing=True)
    else:
        name = "lina-store-reader" + Path(sys.executable).suffix
        shutil.copy(sys.executable, tmp_path / name)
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


def test_unexpected_store_errors_never_show_their_message(caplog):
    secret = "postgresql://lina_app:connection-secret@store.invalid/lina"

    def store():
        raise KeyError(secret)

    search = MemorySearch(Readers(store=store))
    with caplog.at_level(logging.DEBUG):
        found = search.search("needle", sources=["agent"])
        opened = handle_tool_call(search, "brain_get", {"ref": "msg:any"})

    assert found["skipped"] == [{"source": "agent", "reason": "KeyError"}]
    assert json.loads(opened) == {"error": "brain_get failed: KeyError"}
    assert "connection-secret" not in caplog.text
    assert caplog.records


@pytest.mark.parametrize("location", ["empty-path-entry", "checkout-build"])
def test_reader_lookup_ignores_the_checkout(location, tmp_path, store_reader, monkeypatch):
    checkout = tmp_path / "installation"
    directory = checkout if location == "empty-path-entry" else checkout / "target" / "debug"
    directory.mkdir(parents=True, exist_ok=True)
    shutil.copy(sys.executable, directory / ("lina-store-reader" + Path(sys.executable).suffix))
    monkeypatch.setenv("PATH", os.pathsep + str(tmp_path))

    status = store_reader.status()

    assert (status["backend"], status["binary"]) == ("python", None)


@pytest.mark.parametrize("present", [False, True], ids=["absent", "cannot-execute"])
def test_automatic_reader_falls_back_to_python(tmp_path, present, store_reader, memory_store_sql, caplog):
    if present:
        binary = tmp_path / ("lina-store-reader" + Path(sys.executable).suffix)
        binary.write_bytes(b"invalid executable format\n")
        binary.chmod(0o755)
    memory_store_sql("""
        INSERT INTO memory.messages (uid, source, agent_id, role, speaker, content, content_sha256)
        VALUES ('lexical', 'agent', 'synthetic', 'user', 'owner', 'needle in a message', 'fixture')
    """)
    store = MessageStore("synthetic")
    search = MemorySearch(Readers(store=lambda: store))

    with caplog.at_level(logging.WARNING, logger=store_reader.__name__):
        for _ in range(2):
            result = search.search("needle", sources=["agent"], speakers=["owner"])
            assert [hit["ref"] for hit in result["results"]] == ["msg:lexical"]
            assert result["skipped"] == []
        status = store_reader.status()
        assert status["backend"] == "python"
        assert not status["ok"]
        assert bool(status["binary"]) == present
        assert ("could not start" if present else "not found") in status["reason"]
    warnings = [r.getMessage() for r in caplog.records if r.name == store_reader.__name__]
    store.close()
    assert len(warnings) == 1
    assert "python" in warnings[0].lower()
