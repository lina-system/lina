"""memory_search on the Rust reader, and a live backend switch, leave the cached request prefix alone (lina#928)."""

from __future__ import annotations

import json
import os
from contextlib import ExitStack
from itertools import pairwise
from types import SimpleNamespace

from hermes_cli.config import save_config
from hermes_state_store import MessageStore
from plugins.memory.lina import store_reader
from tests.plugins.memory.lina.conftest import lina_env
from tests.plugins.memory.lina.harness import write_home
from tests.plugins.memory.lina.test_cache_order import (
    RecordingModel,
    _agent,
    _configure,
    _wire,
    clock,
    home,
    recording_model,
)

from .test_rust_python_reader_parity import _rust_binary

__all__ = ["clock", "home", "lina_env"]

_SEARCH = {"query": "parityvisibility", "sources": ["agent", "messages"]}


class SearchingModel(RecordingModel):
    """Answer each user turn with one memory_search call, and its result with text."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(SimpleNamespace(
            body=body, compactions=self.server.agent.context_compressor.compression_count))
        message, finish = {"role": "assistant", "content": "done"}, "stop"
        if body["messages"][-1]["role"] == "user":
            call = {"index": 0, "id": f"call_{len(self.server.requests)}", "type": "function",
                    "function": {"name": "memory_search", "arguments": json.dumps(_SEARCH)}}
            message, finish = {"role": "assistant", "content": None, "tool_calls": [call]}, "tool_calls"
        stream = body.get("stream")
        choice = {"index": 0, "delta" if stream else "message": message, "finish_reason": finish}
        reply = {"id": "r", "object": "chat.completion.chunk" if stream else "chat.completion", "model": "m",
                 "choices": [choice], "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}
        payload = (f"data: {json.dumps(reply)}\n\ndata: [DONE]\n\n" if stream else json.dumps(reply)).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def test_request_prefix_survives_rust_search_and_backend_switches(
    parity_store, home, clock, tmp_path, monkeypatch, record_property,
):
    dataset = parity_store
    monkeypatch.setenv("PATH", str(_rust_binary(dataset, tmp_path).parent), prepend=os.pathsep)
    # A profile home named for a synthetic role makes the agent read that role's private rows.
    profile = write_home(home.parent / "profiles" / dataset.agents["bot_a"])
    monkeypatch.setenv("HERMES_HOME", str(profile))
    python_reads = []
    original = MessageStore.search_memory

    def counted(store, *args, **kwargs):
        python_reads.append(store.agent_id)
        return original(store, *args, **kwargs)

    monkeypatch.setattr(MessageStore, "search_memory", counted)
    own = f"msg:{dataset.documents['bot_a:private']}"
    shared = f"msg:{dataset.documents['external']}"
    foreign = set().union(*(uids for role, uids in dataset.private_uids.items() if role != "bot_a"))
    backends = ("rust", "python", "rust")

    with ExitStack() as resources, recording_model() as server:
        resources.callback(store_reader.close)
        server.RequestHandlerClass = SearchingModel
        server.url = f"http://127.0.0.1:{server.server_port}/v1"
        _configure(profile, server.url)
        agent = _agent(profile, server, "sess-reader-prefix", clock.now)
        resources.callback(agent.close)
        history = None
        for turn, backend in enumerate(backends):
            # The first turn runs on the default setting, which must pick the Rust reader.
            if turn:
                save_config({"memory": {"store_reader": backend}}, strip_defaults=False, merge_existing=True)
            before = len(python_reads)
            history = agent.run_conversation(
                f"turn {turn}: look up the room", conversation_history=history)["messages"]
            assert (len(python_reads) > before) == (backend == "python"), (turn, "wrong lexical reader")
            result = server.requests[-1].body["messages"][-1]
            assert result["role"] == "tool", result["role"]
            refs = {hit["ref"] for hit in json.JSONDecoder().raw_decode(
                result["content"], result["content"].index("{"))[0]["results"]}
            assert {own, shared} <= refs, (turn, backend, "the role's rows did not come back")
            assert not {f"msg:{uid}" for uid in foreign} & refs, (turn, backend, "foreign private row")
        requests = list(server.requests)

    assert len(requests) == 2 * len(backends)
    assert requests[0].body["messages"][0]["role"] == "system"
    assert {request.compactions for request in requests} == {0}
    for number, (before_request, after_request) in enumerate(pairwise(requests), start=1):
        assert after_request.body["messages"][0] == before_request.body["messages"][0], (
            f"request {number} changed the system message")
        sent = _wire(before_request)
        assert _wire(after_request)[:len(sent)] == sent, f"request {number} rewrote the previous request"
    record_property("prefix_requests", len(requests))
    record_property("prefix_backend_switches", len(backends) - 1)
