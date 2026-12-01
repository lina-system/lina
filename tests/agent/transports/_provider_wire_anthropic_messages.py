"""``anthropic_messages`` wire cases: the Messages API event stream over the ``anthropic`` SDK.

A loopback URL is a third-party relay to the transport, which strips signed thinking on replay. A case
whose input says ``"route": "native"`` is built as for Anthropic's own API (no base URL override);
only the socket goes to the loopback server.
"""

from __future__ import annotations

import base64
import contextlib
import json
import os
from typing import Any

from tests.agent.transports._provider_wire import API_KEY

API_MODE = "anthropic_messages"
MODEL = "claude-sonnet-4-6"
ENDPOINT = "/v1/messages"
REQUIRES = ("anthropic",)

# Variables the SDK reads by itself; any of them from the host would change the request.
_SDK_ENV = ("ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_CUSTOM_HEADERS")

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
def environment(base_url: str):
    saved = {key: os.environ.pop(key) for key in _SDK_ENV if key in os.environ}
    # Only a native-route client (built without a base URL) reads this.
    os.environ["ANTHROPIC_BASE_URL"] = base_url
    try:
        yield
    finally:
        os.environ.pop("ANTHROPIC_BASE_URL", None)
        os.environ.update(saved)


def agent(base_url: str, spec: dict[str, Any]):
    from run_agent import AIAgent

    built = AIAgent(base_url=base_url, api_key=API_KEY, provider="anthropic", model=spec["model"],
                    api_mode=API_MODE, reasoning_config=spec.get("reasoning_config"), quiet_mode=True,
                    skip_context_files=True, skip_memory=True, enabled_toolsets=[], session_id="wire-fixture")
    if spec.get("route") == "native":
        built._anthropic_base_url = None
        # On the native route a refresh would swap in whatever Anthropic credential the host holds.
        built._try_refresh_anthropic_client_credentials = lambda: False
    return built


def _event(payload: dict[str, Any]) -> str:
    return f"event: {payload['type']}\ndata: {json.dumps(payload, ensure_ascii=False)}\n\n"


def _start(usage: dict[str, Any] | None = None) -> dict[str, Any]:
    return {"type": "message_start", "message": {
        "id": "msg_wire", "type": "message", "role": "assistant", "model": MODEL, "content": [],
        "stop_reason": None, "stop_sequence": None, "usage": usage or {"input_tokens": 120, "output_tokens": 1}}}


def _block(index: int, block: dict[str, Any], *deltas: dict[str, Any]) -> list[dict[str, Any]]:
    return [{"type": "content_block_start", "index": index, "content_block": block},
            *({"type": "content_block_delta", "index": index, "delta": delta} for delta in deltas),
            {"type": "content_block_stop", "index": index}]


def _text(index: int, *pieces: str) -> list[dict[str, Any]]:
    return _block(index, {"type": "text", "text": ""}, *({"type": "text_delta", "text": p} for p in pieces))


def _thinking(index: int, signature: str, *pieces: str) -> list[dict[str, Any]]:
    return _block(index, {"type": "thinking", "thinking": "", "signature": ""},
                  *({"type": "thinking_delta", "thinking": p} for p in pieces),
                  {"type": "signature_delta", "signature": signature})


def _tool(index: int, call_id: str, name: str, *pieces: str) -> list[dict[str, Any]]:
    return _block(index, {"type": "tool_use", "id": call_id, "name": name, "input": {}},
                  *({"type": "input_json_delta", "partial_json": p} for p in pieces))


def _end(stop_reason: str = "end_turn", usage: dict[str, Any] | None = None) -> list[dict[str, Any]]:
    return [{"type": "message_delta", "delta": {"stop_reason": stop_reason, "stop_sequence": None},
             "usage": usage or {"output_tokens": 30}},
            {"type": "message_stop"}]


def _stream(body: list[dict[str, str]], **extra: Any) -> dict[str, Any]:
    return {"status": 200, "headers": {"content-type": "text/event-stream"}, "body": body, **extra}


def _reply(*events: dict[str, Any], **extra: Any) -> dict[str, Any]:
    return _stream([{"text": _event(event)} for event in events], **extra)


def _error(status: int, kind: str, message: str, headers: dict[str, str] | None = None) -> dict[str, Any]:
    body = json.dumps({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_wire"})
    return {"status": status, "headers": {"content-type": "application/json", **(headers or {})},
            "body": [{"text": body}]}


def _korean_reply() -> dict[str, Any]:
    text = "안녕하세요. 무엇을 도와드릴까요?"
    raw = "".join(_event(e) for e in (_start(), *_text(0, text[:8], text[8:]), *_end())).encode("utf-8")
    # Split inside a three-byte Hangul syllable so the client must join bytes across chunks.
    cut = raw.index("무".encode()) + 1
    return _stream([{"base64": base64.b64encode(part).decode("ascii")} for part in (raw[:cut], raw[cut:])])


def _user(text: str) -> list[dict[str, Any]]:
    return [SYSTEM, {"role": "user", "content": text}]


def _case(case: str, description: str, messages: list[dict[str, Any]], responses: list[dict[str, Any]],
          **extra: Any) -> dict[str, Any]:
    return {"case": case, "description": description,
            "input": {"model": MODEL, "messages": messages, "tools": TOOLS, **extra}, "responses": responses}


CASES: list[dict[str, Any]] = [
    _case("plain_text", "One streamed text answer.", _user("Say hello."),
          [_reply(_start(), *_text(0, "Hello", " there."), *_end())]),
    _case("tool_call", "One tool call with its input JSON split across events.", _user("List the files."),
          [_reply(_start(), *_tool(0, "toolu_1", "terminal", "", "{\"command\": ", "\"ls\"}"), *_end("tool_use"))]),
    _case("parallel_tool_calls", "Two tool_use blocks in one assistant turn.",
          _user("List the files and read the readme."),
          [_reply(_start(), *_tool(0, "toolu_1", "terminal", "{\"command\": \"ls\"}"),
                  *_tool(1, "toolu_2", "read_file", "{\"path\": ", "\"README.md\"}"), *_end("tool_use"))]),
    _case("reasoning_replay",
          "On the native route, history replays a signed thinking block; the reply streams thinking before text.",
          [SYSTEM,
           {"role": "user", "content": "What is 2 + 2?"},
           {"role": "assistant", "content": "4.", "reasoning": "Two plus two is four.",
            "reasoning_details": [
                {"type": "thinking", "thinking": "Two plus two is four.", "signature": "sig-fixture-1"}]},
           {"role": "user", "content": "And times 3?"}],
          [_reply(_start(), *_thinking(0, "sig-fixture-2", "Four times three ", "is twelve."),
                  *_text(1, "12."), *_end())],
          route="native", reasoning_config={"enabled": True, "effort": "medium"}),
    _case("rate_limited", "HTTP 429 with a retry-after and a reset header.", _user("Say hello."),
          [_error(429, "rate_limit_error", "Number of requests has exceeded your rate limit.",
                  # retry-after wins over the absolute reset time, so the recorded window ignores the clock.
                  {"retry-after": "7", "anthropic-ratelimit-requests-reset": "2030-01-01T00:00:00Z"})]),
    _case("server_error", "HTTP 500 with an Anthropic error envelope.", _user("Say hello."),
          [_error(500, "api_error", "Internal server error")]),
    _case("mid_stream_disconnect", "The connection drops after the first text delta.", _user("Say hello."),
          [_reply(_start(), *_text(0, "Hel")[:2], disconnect=True)]),
    _case("usage", "Usage with cache read and cache write tokens, plus thinking token details.", _user("Say hello."),
          [_reply(_start({"input_tokens": 200, "output_tokens": 1,
                          "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 300}),
                  *_text(0, "Hello."),
                  *_end(usage={"output_tokens": 40, "output_tokens_details": {"thinking_tokens": 12}}))]),
    _case("korean_reply", "A Korean reply whose bytes split inside a syllable.", _user("인사해 주세요."),
          [_korean_reply()]),
]
