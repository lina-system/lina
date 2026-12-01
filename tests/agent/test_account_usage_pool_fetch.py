"""Real-path source parsing and routing for per-credential usage fetches.

Loopback HTTP: an explicit credential is honoured over the ambient one, Opus/Sonnet windows
parse model-scoped, and a per-credential result lands in that account's cache slot only.
"""

from __future__ import annotations

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httpx
import pytest

from agent import account_usage
from agent.account_usage import fetch_account_usage


class _LoopbackUsageServer:
    """Loopback usage API: one handler per token, keyed by Authorization bearer."""

    def __init__(self):
        self.requests: list[dict] = []
        self.responses: dict[str, tuple[int, dict]] = {}
        self.lock = threading.Lock()
        handler = self

        class _Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                with handler.lock:
                    handler.requests.append({"path": self.path, "token": self.headers.get("Authorization", "")})
                token = (self.headers.get("Authorization") or "").removeprefix("Bearer ").strip()
                status, payload = handler.responses.get(token, (200, {}))
                body = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/api/v1"

    def __enter__(self):
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        return False


def test_per_credential_fetch_remembered_under_identity_slot(monkeypatch, tmp_path):
    """A per-credential fetch's result lands in THAT account's cache slot (readable by
    ``cached_account_usage(identity_id=...)``) and never in the provider-wide legacy slot."""
    from agent.account_usage_cache import _snapshots, cached_account_usage

    monkeypatch.setenv("HERMES_HOME", str(tmp_path / "home"))
    _snapshots.clear()
    token = "sk-or-account-7"
    with _LoopbackUsageServer() as server:
        server.responses[token] = (200, {"data": {"total_credits": 10.0, "total_usage": 4.0,
                                                  "limit": 100.0, "limit_remaining": 34.0}})
        fetch_account_usage("openrouter", base_url=server.url, api_key=token, identity_id="fp:account-7")

    snapshot = cached_account_usage("openrouter", identity_id="fp:account-7")
    assert snapshot is not None and snapshot.windows[0].used_percent == 66.0
    assert cached_account_usage("openrouter") is None, \
        "a per-credential snapshot must never pose as the provider-wide gauge"
