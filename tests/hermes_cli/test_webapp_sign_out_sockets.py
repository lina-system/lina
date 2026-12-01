"""Signing the Webapp out closes every socket the old browser credential opened.

``hermes webapp --sign-out`` (control verb ``webapp-sign-out``) replaces the session token and closes
the live sockets that token authenticated, directly or through a ticket minted with it: they close
at once with code 4401. A socket opened with another credential stays connected. The verb runs on a
control-socket worker thread, not on the sockets' event loops.
"""
import json
from types import SimpleNamespace

import pytest
from starlette.testclient import TestClient

_TOKEN = "a" * 43


def serve_webapp(tmp_path, monkeypatch):
    """The loopback Webapp: ``web_server.app`` on the Webapp surface with a known session token."""
    from pathlib import Path

    from hermes_cli import web_server

    home = tmp_path / ".hermes"
    home.mkdir()
    (home / "config.yaml").write_text("{}", encoding="utf-8")
    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.setattr(web_server.app.state, "ui_surface", "webapp", raising=False)
    monkeypatch.setattr(web_server.app.state, "bound_host", "localhost", raising=False)
    monkeypatch.setattr(web_server.app.state, "auth_required", False, raising=False)
    monkeypatch.setattr(web_server, "_SESSION_TOKEN", _TOKEN)
    return SimpleNamespace(server=web_server, client=TestClient(web_server.app, base_url="http://localhost"))


@pytest.fixture
def webapp(tmp_path, monkeypatch):
    return serve_webapp(tmp_path, monkeypatch)


@pytest.fixture
def sign_out(webapp, tmp_path):
    """The ``webapp-sign-out`` verb of a gateway serving *webapp*, asked over its control socket."""
    from gateway.control_socket import GatewayControlServer
    from gateway.webapp_listener import TOKEN_PATH, register_control_verbs

    server = webapp.server
    home = tmp_path / ".hermes"
    runner = SimpleNamespace(
        session_control_server=GatewayControlServer(home),
        webapp_status={"state": "serving", "url": "http://localhost:9120", "reason": None},
        session_api=SimpleNamespace(app=SimpleNamespace(web=server)))
    register_control_verbs(runner, home)

    def ask():
        raw = json.dumps({"protocol": 1, "verb": "webapp-sign-out", "id": 1, "params": {}}).encode()
        answer = json.loads(runner.session_control_server.handle_request_line(raw, "same-user"))
        assert answer["ok"], answer
        assert (home / TOKEN_PATH).read_text(encoding="utf-8").strip() == server._SESSION_TOKEN != _TOKEN
        return answer["result"]
    return ask


def test_signing_out_with_no_open_tabs_still_replaces_the_credential(webapp, sign_out):
    client = webapp.client
    assert sign_out() == {"signed_out": True, "serving": True, "sign_in_gate": False, "connections_closed": 0}
    assert client.get("/api/desk", headers={"X-Hermes-Session-Token": _TOKEN}).status_code == 401


def test_a_socket_admitted_while_the_token_is_replaced_closes_at_once(monkeypatch):
    """The gate checked the old token, then sign-out replaced it and closed the sockets it knew of
    before this one was tracked: tracking it closes it."""
    import asyncio

    from hermes_cli import browser_credential, web_server, web_session_sockets

    closed = []

    class Socket:
        def __init__(self):
            self.ended = asyncio.Event()

        async def close(self, code, reason):
            closed.append((code, reason))
            self.ended.set()

    async def admit():
        socket = Socket()
        web_session_sockets.track(socket, browser_credential.generation_of(_TOKEN))
        await asyncio.wait_for(socket.ended.wait(), timeout=5)

    monkeypatch.setattr(web_server, "_SESSION_TOKEN", "b" * 43)
    asyncio.run(admit())
    assert closed == [(4401, "Signed out")]
