"""The memory question set distinguishes original evidence from a prior answer."""

import json
from pathlib import Path

from hermes_cli.memory_eval_search import load_questions
from hermes_state_store import MessageStore
from plugins.memory.lina import grade
from plugins.memory.lina.search import MemorySearch, Readers, handle_tool_call
from tests.plugins.memory.lina.test_recall_origin import RecallSQL, seed_turn
from tests.plugins.memory.lina.test_recall_origin import recall_store as recall_store


def test_prior_answer_is_not_evidence_for_the_memory_question(
    recall_store: MessageStore, memory_store_sql: RecallSQL,
) -> None:
    fixtures = Path(__file__).resolve().parents[3] / "fixtures" / "memory_eval"
    question = next(item for item in load_questions(fixtures / "questions.jsonl") if item.id == "a13")
    corpus = [json.loads(line) for line in (fixtures / "corpus.jsonl").read_text(encoding="utf-8").splitlines()
              if line.strip()]
    records = [item for item in corpus if item["ref"].startswith("agent:default:eval-evidence-")]
    for item in records:
        is_answer = item["role"] == "assistant"
        seed_turn(memory_store_sql, item["ref"], item["text"], role=item["role"],
                  speaker=None if is_answer else "owner", date="2026-11-01" if is_answer else "2020-01-01")
    search = MemorySearch(Readers(store=lambda: recall_store))

    found = json.loads(handle_tool_call(
        search, "memory_search", {"query": question.question, "sources": [question.source], "limit": 2}))["results"]

    assert found[0]["ref"] == f"msg:{question.expected[0]}"
    prior_answer = next(hit for hit in found if hit["speaker"] == "agent")
    assert prior_answer["evidence"] is False
    assert prior_answer["origin"] == "agent_answer"
    assert "you said before; not evidence" in grade.recall_text([prior_answer])
