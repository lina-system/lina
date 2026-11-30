"""``chat_completions`` wire cases: the OpenAI Chat Completions stream from a custom endpoint."""

from __future__ import annotations

import base64
import contextlib
import json
from typing import Any

from tests.agent.transports._provider_wire import API_KEY

API_MODE = "chat_completions"
MODEL = "wire-model"
ENDPOINT = "/chat/completions"

SYSTEM = {"role": "system", "content": "You are a test agent."}
TOOLS = [
    {"type": "function", "function": {
        "name": "terminal", "description": "Run a shell command.",
        "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}},
    {"type": "function", "function": {
        "name": "read_file", "description": "Read a file.",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}},
]


@contextlib.contextmanager
def environment(_base_url: str):
    yield


def agent(base_url: str, spec: dict[str, Any]):
    from run_agent import AIAgent

    return AIAgent(base_url=f"{base_url}/v1", api_key=API_KEY, provider="custom", model=spec["model"],
                   api_mode=API_MODE, quiet_mode=True, skip_context_files=True, skip_memory=True,
                   enabled_toolsets=[], session_id="wire-fixture")


def _chunk(delta: dict[str, Any], finish: str | None = None, usage: dict[str, Any] | None = None) -> dict:
    return {"id": "chatcmpl-wire", "object": "chat.completion.chunk", "created": 1700000000, "model": MODEL,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}] if delta is not None else [],
            **({"usage": usage} if usage else {})}


def _sse(*payloads: dict) -> list[dict[str, str]]:
    frames = [{"text": f"data: {json.dumps(p, ensure_ascii=False)}\n\n"} for p in payloads]
    return [*frames, {"text": "data: [DONE]\n\n"}]


def _stream(body: list[dict[str, str]], **extra: Any) -> dict[str, Any]:
    return {"status": 200, "headers": {"content-type": "text/event-stream"}, "body": body, **extra}


def _error(status: int, message: str, kind: str, headers: dict[str, str] | None = None) -> dict[str, Any]:
    body = json.dumps({"error": {"message": message, "type": kind, "code": None}})
    return {"status": status, "headers": {"content-type": "application/json", **(headers or {})},
            "body": [{"text": body}]}


USAGE = {"prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150}


def _tool_delta(index: int, call_id: str, name: str, arguments: str) -> dict:
    return {"tool_calls": [{"index": index, "id": call_id, "type": "function",
                            "function": {"name": name, "arguments": arguments}}]}


def _args_delta(index: int, arguments: str) -> dict:
    return {"tool_calls": [{"index": index, "function": {"arguments": arguments}}]}


def _korean_body() -> list[dict[str, str]]:
    text = "안녕하세요. 무엇을 도와드릴까요?"
    raw = "".join(f"data: {json.dumps(p, ensure_ascii=False)}\n\n" for p in (
        _chunk({"role": "assistant", "content": text[:8]}),
        _chunk({"content": text[8:]}),
        _chunk({}, "stop", USAGE),
    )).encode("utf-8") + b"data: [DONE]\n\n"
    # Split inside a three-byte Hangul syllable so the client must join bytes across chunks.
    cut = raw.index("무".encode("utf-8")) + 1
    return [{"base64": base64.b64encode(part).decode("ascii")} for part in (raw[:cut], raw[cut:])]


def _user(text: str) -> list[dict[str, Any]]:
    return [SYSTEM, {"role": "user", "content": text}]


CASES: list[dict[str, Any]] = [
    {
        "case": "plain_text", "description": "One streamed text answer.",
        "input": {"model": MODEL, "messages": _user("Say hello."), "tools": TOOLS},
        "responses": [_stream(_sse(
            _chunk({"role": "assistant", "content": "Hello"}),
            _chunk({"content": " there."}),
            _chunk({}, "stop"),
        ))],
    },
    {
        "case": "tool_call", "description": "One tool call with arguments split across chunks.",
        "input": {"model": MODEL, "messages": _user("List the files."), "tools": TOOLS},
        "responses": [_stream(_sse(
            _chunk({"role": "assistant", **_tool_delta(0, "call_1", "terminal", "")}),
            _chunk(_args_delta(0, "{\"command\": ")),
            _chunk(_args_delta(0, "\"ls\"}")),
            _chunk({}, "tool_calls"),
        ))],
    },
    {
        "case": "parallel_tool_calls", "description": "Two tool calls in one assistant turn.",
        "input": {"model": MODEL, "messages": _user("List the files and read the readme."), "tools": TOOLS},
        "responses": [_stream(_sse(
            _chunk({"role": "assistant", **_tool_delta(0, "call_1", "terminal", "{\"command\": \"ls\"}")}),
            _chunk(_tool_delta(1, "call_2", "read_file", "{\"path\": ")),
            _chunk(_args_delta(1, "\"README.md\"}")),
            _chunk({}, "tool_calls"),
        ))],
    },
    {
        "case": "reasoning_replay",
        "description": "History carries a prior reasoning turn; the reply streams reasoning before text.",
        "input": {"model": MODEL, "tools": TOOLS, "messages": [
            SYSTEM,
            {"role": "user", "content": "What is 2 + 2?"},
            {"role": "assistant", "content": "4.", "reasoning": "Two plus two is four.",
             "reasoning_content": "Two plus two is four."},
            {"role": "user", "content": "And times 3?"},
        ]},
        "responses": [_stream(_sse(
            _chunk({"role": "assistant", "reasoning_content": "Four times three "}),
            _chunk({"reasoning_content": "is twelve."}),
            _chunk({"content": "12."}),
            _chunk({}, "stop"),
        ))],
    },
    {
        "case": "rate_limited", "description": "HTTP 429 with a retry-after and a reset header.",
        "input": {"model": MODEL, "messages": _user("Say hello."), "tools": TOOLS},
        "responses": [_error(429, "Rate limit reached for requests.", "rate_limit_exceeded",
                             {"retry-after": "7", "x-ratelimit-reset-requests": "7s"})],
    },
    {
        "case": "server_error", "description": "HTTP 500 with an OpenAI error envelope, retried once.",
        "input": {"model": MODEL, "messages": _user("Say hello."), "tools": TOOLS},
        "responses": [_error(500, "The server had an error processing your request.", "server_error")] * 2,
    },
    {
        "case": "mid_stream_disconnect", "description": "The connection drops after the first text chunk.",
        "input": {"model": MODEL, "messages": _user("Say hello."), "tools": TOOLS},
        "responses": [_stream(_sse(_chunk({"role": "assistant", "content": "Hel"}))[:1], disconnect=True)],
    },
    {
        "case": "usage", "description": "A final usage chunk with cached and reasoning token details.",
        "input": {"model": MODEL, "messages": _user("Say hello."), "tools": TOOLS},
        "responses": [_stream(_sse(
            _chunk({"role": "assistant", "content": "Hello."}),
            _chunk({}, "stop"),
            _chunk(None, usage={"prompt_tokens": 1200, "completion_tokens": 40, "total_tokens": 1240,
                                "prompt_tokens_details": {"cached_tokens": 1000},
                                "completion_tokens_details": {"reasoning_tokens": 12}}),
        ))],
    },
    {
        "case": "korean_reply", "description": "A Korean reply whose bytes split inside a syllable.",
        "input": {"model": MODEL, "messages": _user("인사해 주세요."), "tools": TOOLS},
        "responses": [_stream(_korean_body())],
    },
]
