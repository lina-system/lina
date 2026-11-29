"""Original records remain available when newer assistant answers dominate recall."""

from __future__ import annotations

import json
from collections.abc import Iterator
from contextlib import closing
from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Protocol

import pytest

from hermes_state_store import MessageStore
from plugins.memory.lina import grade
from plugins.memory.lina.search import Hit, MemorySearch, Readers, fuse, handle_tool_call

_EMBEDDING = [1.0] + [0.0] * 1023


@pytest.mark.parametrize("source,speaker", [("agent", "owner"), ("lcm", "summary"), ("repo", "file")])
def test_original_records_precede_repeated_recent_answers(source, speaker):
    original = Hit(source, "original", "The hub is a server.", "2020-01-01T00:00:00+00:00",
                   None, speaker, grade="owner")
    answer = Hit("agent", "answer", "The hub is a herb garden.", "2026-11-01T00:00:00+00:00",
                 None, "agent", grade="agent")
    results = fuse([[answer, original], [answer]], 2, datetime(2026, 11, 1, tzinfo=UTC))

    assert [hit["ref"] for hit in results] == ["original", "answer"]
    assert results[0]["origin"] == "original_record"
    assert results[1]["origin"] == "agent_answer"
    assert results[1]["evidence"] is False
    assert "you said before" in grade.recall_text(results).lower()
    assert "not evidence" in grade.recall_text(results).lower()


class RecallSQL(Protocol):
    def __call__(self, sql: str, params: tuple[str | int | None, ...], /) -> list[tuple[int]]: ...


@pytest.fixture
def recall_store() -> Iterator[MessageStore]:
    with closing(MessageStore("default")) as store:
        yield store


def seed_turn(
    sql: RecallSQL,
    uid: str,
    text: str,
    *,
    role: str = "user",
    speaker: str | None = None,
    date: str = "2020-01-01",
) -> int:
    [(message_id,)] = sql(
        """INSERT INTO memory.messages
           (uid, source, agent_id, session_id, role, speaker, content, content_sha256, ts)
           VALUES (%s, 'agent', 'default', 'synthetic', %s, %s, %s, 'fixture', %s)
           RETURNING message_id""",
        (uid, role, speaker, text, date),
    )
    return message_id


def _embed_turn(sql: RecallSQL, message_id: int, axis: int = 0) -> None:
    vector = "[" + ",".join("1" if i == axis else "0" for i in range(len(_EMBEDDING))) + "]"
    sql(
        """WITH chunk AS (
               INSERT INTO vec.chunks (source, agent_id, message_ids, text)
               SELECT source, agent_id, ARRAY[message_id], content
               FROM memory.messages WHERE message_id = %s
               RETURNING chunk_id
           )
           INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
           SELECT 'chunk', chunk_id, 'default', 'synthetic', 1024, %s::vector FROM chunk""",
        (message_id, vector),
    )


@pytest.mark.parametrize("semantic", [False, True])
def test_original_turn_survives_source_limit_and_open_preserves_origin(
    semantic: bool, recall_store: MessageStore, memory_store_sql: RecallSQL,
) -> None:
    for i in range(12):
        # The repeated term gives the competing answers a lexical advantage even after recency decays.
        text = "The hub is a herb garden." if i == 0 else "The hub is a herb garden. The hub has herbs."
        answer = seed_turn(memory_store_sql, f"answer-{i}", text, role="assistant", date="2026-11-01")
        if semantic:
            _embed_turn(memory_store_sql, answer)
    owner = seed_turn(memory_store_sql, "owner", "The hub is a server.", speaker="owner")
    if semantic:
        _embed_turn(memory_store_sql, owner, axis=1)
    embedder = SimpleNamespace(model="synthetic", embed_one=lambda text: _EMBEDDING) if semantic else None
    search = MemorySearch(Readers(store=lambda: recall_store, embedder=lambda: embedder))
    query = "network appliance" if semantic else "hub"

    result = json.loads(handle_tool_call(search, "memory_search", {"query": query, "sources": ["agent"], "limit": 1}))
    assert [hit["ref"] for hit in result["results"]] == ["msg:owner"]
    opened = json.loads(handle_tool_call(search, "memory_open", {"ref": "msg:answer-0"}))
    assert opened["origin"] == "agent_answer"
    assert opened["evidence"] is False
    assert opened["text"] == "The hub is a herb garden."


@pytest.mark.parametrize("semantic", [False, True])
def test_unattributed_records_stay_searchable_without_becoming_owner_evidence(
    semantic: bool, recall_store: MessageStore, memory_store_sql: RecallSQL,
) -> None:
    unattributed = seed_turn(memory_store_sql, "unattributed", "The hub is a server.")
    if semantic:
        _embed_turn(memory_store_sql, unattributed)
    embedder = SimpleNamespace(model="synthetic", embed_one=lambda text: _EMBEDDING) if semantic else None
    search = MemorySearch(Readers(store=lambda: recall_store, embedder=lambda: embedder))
    query = "network appliance" if semantic else "hub"

    found = search.search(query, sources=["agent"], limit=1)["results"]

    assert [hit["ref"] for hit in found] == ["msg:unattributed"]
    assert found[0]["speaker"] == "unknown"
    assert found[0]["grade"] == "external"
    assert found[0]["evidence"] is False
