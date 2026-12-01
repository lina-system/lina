"""The read-limit policy handed to the Rust turn host matches Python's per-request limit."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from agent.chat_completion_stream_timeouts import stream_socket_timeouts, stream_stale_timeout
from tests.tui_gateway import test_rust_turn_plan
from tui_gateway.rust_turn_plan import prepare_rust_turn

pytestmark = pytest.mark.platforms("linux")
turn = test_rust_turn_plan.turn

FIXTURE = json.loads(
    (Path(__file__).parents[2] / "crates/lina-turn-host/tests/fixtures/stream_read_limit.json")
    .read_text(encoding="utf-8")
)


def _body(agent, filler_chars: int, image_chars: int) -> dict:
    messages = [
        {"role": "system", "content": "You are terse."},
        {"role": "user", "content": "x" * filler_chars},
    ]
    if image_chars:
        image = {"url": "data:image/png;base64," + "A" * image_chars}
        messages.append({"role": "user", "content": [{"type": "image_url", "image_url": image}]})
    return {"model": agent.model, "messages": messages, "tools": []}


def test_plan_policy_gives_python_read_limit_as_context_grows(turn, monkeypatch):
    session, frame, _ = turn
    agent = session["agent"]
    for name in ("HERMES_STREAM_READ_TIMEOUT", "HERMES_STREAM_STALE_TIMEOUT", "HERMES_API_TIMEOUT"):
        monkeypatch.delenv(name, raising=False)
    agent.base_url = agent._client_kwargs["base_url"] = "https://model.example/v1"

    plan, _ = prepare_rust_turn("runtime", session, frame)

    assert plan["params"]["stream_read_timeout"] == FIXTURE["policy"]
    for case in FIXTURE["cases"]:
        body = _body(agent, case["filler_chars"], case["image_chars"])
        _, read, _ = stream_socket_timeouts(agent, stream_stale_timeout(agent, body))
        assert read == case["read"], case["name"]
