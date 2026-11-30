"""Replay of the language-neutral provider wire fixtures in ``tests/fixtures/provider_wire/``.

A fixture holds the exchanges of one request through one ``api_mode``: what Python sent (method,
path, headers, JSON body) and the raw response bytes it got back, plus what Python made of them.
``replay`` serves the recorded responses from a loopback server, drives the real ``AIAgent``
request path at it and returns what Python sent and produced this time, in the fixture's shape.
The format is documented in the fixture directory's README.
"""

from __future__ import annotations

import base64
import json
import re
import socket
import sys
import threading
import time
from dataclasses import asdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

FIXTURE_ROOT = Path(__file__).resolve().parents[2] / "fixtures" / "provider_wire"
FORMAT = 1
API_KEY = "wire-fixture-key"
SECRET = "<SECRET>"
# The loopback base URL as fixtures spell it: the replay port changes every run.
LOOPBACK = "http://127.0.0.1:<PORT>"

# Request headers that name a credential: the value is replaced, keeping an auth scheme word.
SECRET_HEADERS = frozenset({
    "authorization", "x-api-key", "api-key", "cookie", "proxy-authorization", "x-amz-security-token",
})
# Request headers that depend on the client library, the host or the clock, never on the transport.
VOLATILE_HEADERS = frozenset({
    "host", "content-length", "connection", "accept-encoding", "user-agent", "x-amz-date",
    "amz-sdk-invocation-id", "amz-sdk-request", "x-amz-user-agent",
})
VOLATILE_HEADER_PREFIXES = ("x-stainless-",)
_AUTH_SCHEME = re.compile(r"[A-Za-z][A-Za-z0-9-]{0,30}")


def recorded_headers(headers: Any) -> dict[str, str]:
    """Lowercased request headers with volatile ones dropped and credentials replaced."""
    out: dict[str, str] = {}
    for name, value in headers.items():
        key = name.lower()
        if key in VOLATILE_HEADERS or key.startswith(VOLATILE_HEADER_PREFIXES):
            continue
        if key in SECRET_HEADERS:
            scheme, _, rest = value.partition(" ")
            value = f"{scheme} {SECRET}" if rest and _AUTH_SCHEME.fullmatch(scheme) else SECRET
        out[key] = value
    return dict(sorted(out.items()))


def response_chunks(body: list[dict[str, str]]) -> list[bytes]:
    return [base64.b64decode(c["base64"]) if "base64" in c else c["text"].encode("utf-8") for c in body]


class _ReplayServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, responses: list[dict[str, Any]], endpoint: str):
        super().__init__(("127.0.0.1", 0), _Handler)
        self.responses = list(responses)
        self.endpoint = endpoint
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()

    def handle_error(self, request, client_address):
        # A client dropping its end of a scripted disconnect is part of the case, not a server fault.
        if not isinstance(sys.exc_info()[1], ConnectionError):
            super().handle_error(request, client_address)

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.server_address[1]}"


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: _ReplayServer

    def log_message(self, *_args):
        pass

    def do_GET(self):
        self._serve()

    def do_POST(self):
        self._serve()

    def _serve(self):
        length = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            body: Any = json.loads(raw) if raw else None
        except ValueError:
            body = {"base64": base64.b64encode(raw).decode("ascii")}
        if not self.path.split("?")[0].endswith(self.server.endpoint):
            # Capability and catalog probes are not part of the model request.
            self._send(404, {"content-type": "application/json"}, [b'{"error":"not found"}'], False)
            return
        with self.server.lock:
            self.server.requests.append({
                "method": self.command, "path": self.path,
                "headers": recorded_headers(self.headers), "body": body,
            })
            response = self.server.responses.pop(0) if self.server.responses else None
        if response is None:
            self._send(599, {"content-type": "application/json"}, [b'{"error":"no recorded response left"}'], False)
            return
        self._send(response["status"], response["headers"], response_chunks(response["body"]),
                   response.get("disconnect", False))

    def _send(self, status: int, headers: dict[str, str], chunks: list[bytes], disconnect: bool):
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name, value)
        self.send_header("transfer-encoding", "chunked")
        self.end_headers()
        for chunk in chunks:
            self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
            self.wfile.flush()
        if disconnect:
            # No terminating chunk: the client sees the connection drop mid-body.
            self.connection.shutdown(socket.SHUT_RDWR)
            self.close_connection = True
            return
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


def _normalized(agent: Any, response: Any) -> dict[str, Any]:
    from agent.turn_truncation import normalize_response_for_agent
    from agent.usage_pricing import normalize_usage

    result = asdict(normalize_response_for_agent(agent, response))
    result["usage"] = None
    usage = getattr(response, "usage", None)
    if usage:
        canonical = normalize_usage(usage, provider=agent.provider, api_mode=agent.api_mode)
        result["usage"] = {k: v for k, v in asdict(canonical).items() if k not in ("raw_usage", "request_count")}
    return json.loads(json.dumps(result, ensure_ascii=False, default=str))


def _error(agent: Any, exc: BaseException) -> dict[str, Any]:
    """The failure as the turn sees it: classification and the reset window, without SDK wording."""
    from agent.agent_runtime_helpers import extract_api_error_context
    from agent.error_classifier import classify_api_error

    response = getattr(exc, "response", None)
    # botocore's ClientError carries the response as a dict with the status in its metadata.
    wire_status = response.get("ResponseMetadata", {}).get("HTTPStatusCode") if isinstance(response, dict) else None
    classified = classify_api_error(exc, provider=agent.provider, model=agent.model, base_url=agent.base_url)
    now = time.time()
    context = extract_api_error_context(exc)
    try:
        reset_after = round(float(context["reset_at"]) - now)
    except (KeyError, TypeError, ValueError):
        reset_after = None
    return {
        "type": type(exc).__name__,
        "status": getattr(exc, "status_code", None) or getattr(response, "status_code", None) or wire_status,
        "reason": classified.reason.value,
        "retryable": classified.retryable,
        "provider_code": context.get("reason"),
        "reset_after_seconds": reset_after,
    }


def replay(fixture: dict[str, Any], mode: Any) -> dict[str, Any]:
    """Serve ``fixture``'s responses, run its input through ``mode``'s agent; return what happened."""
    from agent.chat_completion_helpers import build_api_kwargs, interruptible_streaming_api_call

    server = _ReplayServer([exchange["response"] for exchange in fixture["exchanges"]], mode.ENDPOINT)
    spec = json.loads(json.dumps(fixture["input"]).replace(LOOPBACK, server.base_url))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    deltas: list[str] = []
    try:
        with mode.environment(server.base_url):
            agent = mode.agent(server.base_url, spec)
            agent.stream_delta_callback = deltas.append
            kwargs = build_api_kwargs(agent, spec["messages"], spec.get("tools"))
            try:
                outcome = {"result": _normalized(agent, interruptible_streaming_api_call(agent, kwargs))}
            except Exception as exc:  # the recorded outcome of a failed request is the error itself
                outcome = {"error": _error(agent, exc)}
    finally:
        server.shutdown()
        server.server_close()
    observed = {"requests": server.requests, "expected": {**outcome, "deltas": [d for d in deltas if d]}}
    return json.loads(json.dumps(observed, ensure_ascii=False).replace(server.base_url, LOOPBACK))


def load_fixtures() -> list[tuple[Path, dict[str, Any]]]:
    return [(path, json.loads(path.read_text(encoding="utf-8")))
            for path in sorted(FIXTURE_ROOT.glob("*/*.json"))]


MODE_MODULES = {
    api_mode: f"tests.agent.transports._provider_wire_{api_mode}"
    for api_mode in ("chat_completions", "anthropic_messages", "codex_responses", "bedrock_converse")
}


def mode_module(api_mode: str) -> Any:
    import importlib

    return importlib.import_module(MODE_MODULES[api_mode])
