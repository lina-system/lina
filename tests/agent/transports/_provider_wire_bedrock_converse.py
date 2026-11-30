"""``bedrock_converse`` wire cases: the Bedrock Runtime ConverseStream event stream through boto3."""

from __future__ import annotations

import base64
import binascii
import contextlib
import json
import os
import struct
from typing import Any

from tests.agent.transports._provider_wire import API_KEY

API_MODE = "bedrock_converse"
MODEL = "anthropic.claude-sonnet-4-5-20250929-v1:0"
ENDPOINT = "/converse-stream"
REQUIRES = ("boto3",)

SYSTEM = {"role": "system", "content": "You are a test agent."}
TOOLS = [
    {"type": "function", "function": {
        "name": "terminal", "description": "Run a shell command.",
        "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}},
    {"type": "function", "function": {
        "name": "read_file", "description": "Read a file.",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}},
]

# Ambient AWS settings that would change the credential, the signature or the destination.
_UNSET = (
    "AWS_PROFILE", "AWS_DEFAULT_PROFILE", "AWS_SESSION_TOKEN", "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
)


@contextlib.contextmanager
def environment(base_url: str):
    from agent.bedrock_adapter import reset_client_cache

    values = {
        # The global override keeps any control-plane probe on loopback too.
        "AWS_ENDPOINT_URL": base_url, "AWS_ENDPOINT_URL_BEDROCK_RUNTIME": base_url,
        "AWS_ACCESS_KEY_ID": "wire-access-id", "AWS_SECRET_ACCESS_KEY": "wire-secret-value",
        "AWS_REGION": "us-east-1", "AWS_DEFAULT_REGION": "us-east-1",
        "AWS_CONFIG_FILE": os.devnull, "AWS_SHARED_CREDENTIALS_FILE": os.devnull,
        "AWS_EC2_METADATA_DISABLED": "true", "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
    }
    saved = {key: os.environ.get(key) for key in (*values, *_UNSET)}
    os.environ.update(values)
    for key in _UNSET:
        os.environ.pop(key, None)
    # A cached client keeps the previous replay server's endpoint.
    reset_client_cache()
    try:
        yield
    finally:
        reset_client_cache()
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def agent(base_url: str, spec: dict[str, Any]):
    from run_agent import AIAgent

    built = AIAgent(base_url=base_url, api_key=API_KEY, provider="bedrock", model=spec["model"],
                    api_mode=API_MODE, quiet_mode=True, skip_context_files=True, skip_memory=True,
                    enabled_toolsets=[], session_id="wire-fixture")
    built.reasoning_config = spec.get("reasoning_config")
    return built


def _header(name: str, value: str) -> bytes:
    n, v = name.encode(), value.encode()
    return struct.pack("!B", len(n)) + n + b"\x07" + struct.pack("!H", len(v)) + v  # 7 = string value


def _frame(event_type: str, payload: dict[str, Any]) -> bytes:
    """One ``application/vnd.amazon.eventstream`` message: prelude, its CRC, headers, payload, message CRC."""
    headers = b"".join(_header(k, v) for k, v in (
        (":event-type", event_type), (":content-type", "application/json"), (":message-type", "event")))
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    prelude = struct.pack("!II", 16 + len(headers) + len(body), len(headers))
    message = prelude + struct.pack("!I", binascii.crc32(prelude)) + headers + body
    return message + struct.pack("!I", binascii.crc32(message))


def _chunks(*parts: bytes) -> list[dict[str, str]]:
    return [{"base64": base64.b64encode(part).decode("ascii")} for part in parts]


def _start() -> bytes:
    return _frame("messageStart", {"role": "assistant"})


def _delta(index: int, delta: dict[str, Any]) -> bytes:
    return _frame("contentBlockDelta", {"contentBlockIndex": index, "delta": delta})


def _block_stop(index: int) -> bytes:
    return _frame("contentBlockStop", {"contentBlockIndex": index})


def _text(index: int, *pieces: str) -> list[bytes]:
    # Text blocks have no contentBlockStart on this wire.
    return [*(_delta(index, {"text": p}) for p in pieces), _block_stop(index)]


def _tool(index: int, call_id: str, name: str, *pieces: str) -> list[bytes]:
    start = {"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": call_id, "name": name}}}
    return [_frame("contentBlockStart", start),
            *(_delta(index, {"toolUse": {"input": p}}) for p in pieces), _block_stop(index)]


def _end(stop_reason: str, **usage: int) -> list[bytes]:
    counts = {"inputTokens": 120, "outputTokens": 30, "totalTokens": 150, **usage}
    return [_frame("messageStop", {"stopReason": stop_reason}),
            _frame("metadata", {"usage": counts, "metrics": {"latencyMs": 7}})]


def _stream(body: list[dict[str, str]], **extra: Any) -> dict[str, Any]:
    return {"status": 200, "headers": {"content-type": "application/vnd.amazon.eventstream"}, "body": body, **extra}


def _reply(*frames: bytes) -> dict[str, Any]:
    return _stream(_chunks(_start(), *frames))


def _error(status: int, message: str, kind: str, headers: dict[str, str] | None = None) -> dict[str, Any]:
    return {"status": status,
            "headers": {"content-type": "application/json", "x-amzn-errortype": kind, **(headers or {})},
            "body": [{"text": json.dumps({"message": message})}]}


def _korean_body() -> list[dict[str, str]]:
    text = "안녕하세요. 무엇을 도와드릴까요?"
    raw = b"".join((_start(), *_text(0, text[:8], text[8:]), *_end("end_turn")))
    # Split inside a three-byte Hangul syllable so the client must join bytes across chunks.
    cut = raw.index("무".encode()) + 1
    return _chunks(raw[:cut], raw[cut:])


def _user(text: str) -> list[dict[str, Any]]:
    return [SYSTEM, {"role": "user", "content": text}]


def _input(messages: list[dict[str, Any]], **extra: Any) -> dict[str, Any]:
    return {"model": MODEL, "messages": messages, "tools": TOOLS, **extra}


_PRIOR_THINKING = "Two plus two is four."

CASES: list[dict[str, Any]] = [
    {
        "case": "plain_text", "description": "One streamed text answer.",
        "input": _input(_user("Say hello.")),
        "responses": [_reply(*_text(0, "Hello", " there."), *_end("end_turn"))],
    },
    {
        "case": "tool_call", "description": "One tool call with arguments split across events.",
        "input": _input(_user("List the files.")),
        "responses": [_reply(*_tool(0, "tooluse_1", "terminal", "{\"command\": ", "\"ls\"}"), *_end("tool_use"))],
    },
    {
        "case": "parallel_tool_calls", "description": "Two tool calls in one assistant turn.",
        "input": _input(_user("List the files and read the readme.")),
        "responses": [_reply(
            *_tool(0, "tooluse_1", "terminal", "{\"command\": \"ls\"}"),
            *_tool(1, "tooluse_2", "read_file", "{\"path\": ", "\"README.md\"}"),
            *_end("tool_use"),
        )],
    },
    {
        "case": "reasoning_replay",
        "description": "History carries a prior signed reasoning turn; the reply streams reasoning before text.",
        "input": _input([
            SYSTEM,
            {"role": "user", "content": "What is 2 + 2?"},
            {"role": "assistant", "content": "4.", "reasoning": _PRIOR_THINKING,
             "reasoning_content": _PRIOR_THINKING, "reasoning_details": [
                 {"type": "thinking", "thinking": _PRIOR_THINKING, "signature": "sig-fixture-1"},
                 {"type": "bedrock.native_assistant", "model": MODEL},
             ]},
            {"role": "user", "content": "And times 3?"},
        ], reasoning_config={"enabled": True, "effort": "medium"}),
        "responses": [_reply(
            _delta(0, {"reasoningContent": {"text": "Four times three "}}),
            _delta(0, {"reasoningContent": {"text": "is twelve."}}),
            _delta(0, {"reasoningContent": {"signature": "sig-fixture-2"}}),
            _block_stop(0),
            *_text(1, "12."),
            *_end("end_turn"),
        )],
    },
    {
        "case": "rate_limited", "description": "HTTP 429 ThrottlingException with a retry-after and a reset header.",
        "input": _input(_user("Say hello.")),
        "responses": [_error(429, "Too many requests, please wait before trying again.", "ThrottlingException",
                             {"retry-after": "7", "x-ratelimit-reset": "7"})],
    },
    {
        "case": "server_error",
        "description": "HTTP 500 InternalServerException; the request path makes one attempt.",
        "input": _input(_user("Say hello.")),
        "responses": [_error(500, "The system encountered an unexpected error.", "InternalServerException")],
    },
    {
        "case": "mid_stream_disconnect", "description": "The connection drops after the first text delta.",
        "input": _input(_user("Say hello.")),
        "responses": [_stream(_chunks(_start(), _delta(0, {"text": "Hel"})), disconnect=True)],
    },
    {
        "case": "usage", "description": "A metadata event with cache read and cache write token counts.",
        "input": _input(_user("Say hello.")),
        "responses": [_reply(*_text(0, "Hello."), *_end(
            "end_turn", inputTokens=200, outputTokens=40, totalTokens=1540,
            cacheReadInputTokens=1000, cacheWriteInputTokens=300,
        ))],
    },
    {
        "case": "korean_reply", "description": "A Korean reply whose bytes split inside a syllable.",
        "input": _input(_user("인사해 주세요.")),
        "responses": [_stream(_korean_body())],
    },
]
