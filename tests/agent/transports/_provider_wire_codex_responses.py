"""``codex_responses`` wire cases: the OpenAI Responses stream from a custom endpoint."""

from __future__ import annotations

import base64
import contextlib
import json
from typing import Any

from tests.agent.transports._provider_wire import API_KEY, LOOPBACK

API_MODE = "codex_responses"
MODEL = "wire-model"
ENDPOINT = "/responses"
REQUIRES = ("openai",)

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


def _response(status: str, output: list[dict], usage: dict | None = None) -> dict:
    return {"id": "resp_wire", "object": "response", "created_at": 1700000000, "model": MODEL, "status": status,
            "output": output, "parallel_tool_calls": True, "tool_choice": "auto", "tools": [],
            **({"usage": usage} if usage else {})}


def _usage(inp: int, out: int, cached: int = 0, reasoning: int = 0) -> dict:
    return {"input_tokens": inp, "output_tokens": out, "total_tokens": inp + out,
            "input_tokens_details": {"cached_tokens": cached},
            "output_tokens_details": {"reasoning_tokens": reasoning}}


def _added(index: int, item: dict) -> dict:
    return {"type": "response.output_item.added", "output_index": index, "item": item}


def _done(index: int, item: dict) -> dict:
    return {"type": "response.output_item.done", "output_index": index, "item": item}


def _message(index: int, *deltas: str) -> tuple[list[dict], dict]:
    item = {"id": f"msg_wire_{index}", "type": "message", "role": "assistant"}
    done = {**item, "status": "completed",
            "content": [{"type": "output_text", "text": "".join(deltas), "annotations": []}]}
    return [
        _added(index, {**item, "status": "in_progress", "content": []}),
        *({"type": "response.output_text.delta", "item_id": item["id"], "output_index": index,
           "content_index": 0, "delta": d, "logprobs": []} for d in deltas),
        _done(index, done),
    ], done


def _call(index: int, name: str, *deltas: str) -> tuple[list[dict], dict]:
    item = {"id": f"fc_wire_{index}", "type": "function_call", "call_id": f"call_{index + 1}", "name": name}
    done = {**item, "arguments": "".join(deltas), "status": "completed"}
    ids = {"item_id": item["id"], "output_index": index}
    return [
        _added(index, {**item, "arguments": "", "status": "in_progress"}),
        *({"type": "response.function_call_arguments.delta", **ids, "delta": d} for d in deltas),
        {"type": "response.function_call_arguments.done", **ids, "name": name, "arguments": done["arguments"]},
        _done(index, done),
    ], done


def _reasoning(index: int, *deltas: str) -> tuple[list[dict], dict]:
    item = {"id": f"rs_wire_{index}", "type": "reasoning"}
    done = {**item, "summary": [{"type": "summary_text", "text": "".join(deltas)}],
            "encrypted_content": "encrypted-fixture-2"}
    return [
        _added(index, {**item, "summary": []}),
        *({"type": "response.reasoning_summary_text.delta", "item_id": item["id"], "output_index": index,
           "summary_index": 0, "delta": d} for d in deltas),
        _done(index, done),
    ], done


def _events(*items: tuple[list[dict], dict], usage: dict | None = None) -> list[dict]:
    events = [{"type": "response.created", "response": _response("in_progress", [])}]
    for item_events, _ in items:
        events.extend(item_events)
    events.append({"type": "response.completed", "response": _response(
        "completed", [done for _, done in items], usage or _usage(120, 30))})
    return [{**event, "sequence_number": n} for n, event in enumerate(events)]


def _frame(event: dict) -> str:
    return f"event: {event['type']}\ndata: {json.dumps(event, ensure_ascii=False)}\n\n"


def _stream(body: list[dict[str, str]], **extra: Any) -> dict[str, Any]:
    return {"status": 200, "headers": {"content-type": "text/event-stream"}, "body": body, **extra}


def _sse(*items: tuple[list[dict], dict], usage: dict | None = None) -> dict[str, Any]:
    return _stream([{"text": _frame(e)} for e in _events(*items, usage=usage)])


def _error(status: int, message: str, kind: str, headers: dict[str, str] | None = None) -> dict[str, Any]:
    body = json.dumps({"error": {"message": message, "type": kind, "code": None}})
    return {"status": status, "headers": {"content-type": "application/json", **(headers or {})},
            "body": [{"text": body}]}


def _disconnected() -> dict[str, Any]:
    events = _events(_message(0, "Hel"))[:3]  # created, item added, first text delta
    return _stream([{"text": _frame(e)} for e in events], disconnect=True)


def _korean() -> dict[str, Any]:
    text = "안녕하세요. 무엇을 도와드릴까요?"
    raw = "".join(_frame(e) for e in _events(_message(0, text[:8], text[8:]))).encode("utf-8")
    # Split inside a three-byte Hangul syllable so the client must join bytes across chunks.
    cut = raw.index("무".encode()) + 1
    return _stream([{"base64": base64.b64encode(part).decode("ascii")} for part in (raw[:cut], raw[cut:])])


def _user(text: str) -> list[dict[str, Any]]:
    return [SYSTEM, {"role": "user", "content": text}]


def _case(case: str, description: str, messages: list[dict], *responses: dict) -> dict[str, Any]:
    return {"case": case, "description": description,
            "input": {"model": MODEL, "messages": messages, "tools": TOOLS}, "responses": list(responses)}


# A stored assistant row as the agent keeps it: the opaque reasoning item with its issuer stamp, and the message item.
_REPLAYED_TURN = {
    "role": "assistant", "content": "4.", "reasoning": "Two plus two is four.",
    "codex_reasoning_items": [{"type": "reasoning", "id": "rs_wire_prior", "encrypted_content": "encrypted-fixture-1",
                               "_issuer_kind": f"other:{LOOPBACK}/v1", "_issuer_model": MODEL,
                               "summary": [{"type": "summary_text", "text": "Two plus two is four."}]}],
    "codex_message_items": [{"type": "message", "role": "assistant", "status": "completed", "id": "msg_wire_prior",
                             "content": [{"type": "output_text", "text": "4."}]}],
}

CASES: list[dict[str, Any]] = [
    _case("plain_text", "One streamed text answer.", _user("Say hello."), _sse(_message(0, "Hello", " there."))),
    _case("tool_call", "One tool call with arguments split across events.", _user("List the files."),
          _sse(_call(0, "terminal", "{\"command\": ", "\"ls\"}"))),
    _case("parallel_tool_calls", "Two tool calls in one assistant turn.",
          _user("List the files and read the readme."),
          _sse(_call(0, "terminal", "{\"command\": \"ls\"}"),
               _call(1, "read_file", "{\"path\": ", "\"README.md\"}"))),
    _case("reasoning_replay", "History carries a prior reasoning item; the reply streams reasoning before text.",
          [SYSTEM, {"role": "user", "content": "What is 2 + 2?"}, _REPLAYED_TURN,
           {"role": "user", "content": "And times 3?"}],
          _sse(_reasoning(0, "Four times three ", "is twelve."), _message(1, "12."))),
    _case("rate_limited", "HTTP 429 with a retry-after and a reset header.", _user("Say hello."),
          _error(429, "Rate limit reached for requests.", "rate_limit_exceeded",
                 {"retry-after": "7", "x-ratelimit-reset-requests": "7s"})),
    _case("server_error", "HTTP 500 with an OpenAI error envelope, not retried by the request path.", _user("Say hello."),
          _error(500, "The server had an error processing your request.", "server_error")),
    _case("mid_stream_disconnect", "The connection drops after the first text delta, retried once.",
          _user("Say hello."), *[_disconnected()] * 2),
    _case("usage", "Completed usage with cached and reasoning token details.", _user("Say hello."),
          _sse(_message(0, "Hello."), usage=_usage(1200, 40, cached=1000, reasoning=12))),
    _case("korean_reply", "A Korean reply whose bytes split inside a syllable.", _user("인사해 주세요."), _korean()),
]
