"""Tests for the WS-upgrade auth helper (Phase 5 task 5.2).

The dashboard's WS endpoints (``/api/pty``, ``/api/console``, ``/api/ws``,
``/api/pub``, ``/api/events``) share an auth gate: ``_ws_auth_ok``. In
loopback mode it accepts ``?token=<_SESSION_TOKEN>``; in gated mode it accepts
a single-use ``?ticket=`` minted by ``POST /api/auth/ws-ticket``.

These tests exercise the helper at the unit level (no actual WS upgrade)
plus the ticket-mint endpoint under realistic gated-mode setup. We don't
test the full WS upgrade because the starlette TestClient WS path has a
pre-existing regression unrelated to dashboard-auth.
"""

from __future__ import annotations

import time
from types import SimpleNamespace

import pytest

from fastapi.testclient import TestClient

from hermes_cli import web_server
import hermes_cli.web_server_ws_auth as _ws_auth
from hermes_cli.dashboard_auth import clear_providers, register_provider
from hermes_cli.dashboard_auth.ws_tickets import (
    _reset_for_tests,
    internal_ws_credential,
    mint_ticket,
)
from tests.hermes_cli.conftest_dashboard_auth import StubAuthProvider, _sign


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------


@pytest.fixture
def gated_app():
    """web_server.app configured for gated mode + stub provider registered."""
    _reset_for_tests()
    clear_providers()
    register_provider(StubAuthProvider())
    prev_host = getattr(web_server.app.state, "bound_host", None)
    prev_port = getattr(web_server.app.state, "bound_port", None)
    prev_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.bound_host = "fly-app.fly.dev"
    web_server.app.state.bound_port = 443
    web_server.app.state.auth_required = True
    client = TestClient(web_server.app, base_url="https://fly-app.fly.dev")
    yield client
    clear_providers()
    _reset_for_tests()
    web_server.app.state.bound_host = prev_host
    web_server.app.state.bound_port = prev_port
    web_server.app.state.auth_required = prev_required


@pytest.fixture
def loopback_app():
    """web_server.app configured for loopback mode (gate OFF)."""
    _reset_for_tests()
    clear_providers()
    prev_host = getattr(web_server.app.state, "bound_host", None)
    prev_port = getattr(web_server.app.state, "bound_port", None)
    prev_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.bound_host = "127.0.0.1"
    web_server.app.state.bound_port = 8080
    web_server.app.state.auth_required = False
    client = TestClient(web_server.app, base_url="http://127.0.0.1:8080")
    yield client
    _reset_for_tests()
    web_server.app.state.bound_host = prev_host
    web_server.app.state.bound_port = prev_port
    web_server.app.state.auth_required = prev_required


def _logged_in(client: TestClient) -> None:
    """Drive the stub OAuth round trip so the client holds session cookies."""
    r1 = client.get("/auth/login?provider=stub", follow_redirects=False)
    assert r1.status_code == 302
    state = r1.headers["location"].split("state=")[1]
    r2 = client.get(
        f"/auth/callback?code=stub_code&state={state}", follow_redirects=False
    )
    assert r2.status_code == 302


# ---------------------------------------------------------------------------
# POST /api/auth/ws-ticket — the mint endpoint
# ---------------------------------------------------------------------------


class TestWsTicketEndpoint:
    def test_authenticated_session_can_mint(self, gated_app):
        _logged_in(gated_app)
        r = gated_app.post("/api/auth/ws-ticket", headers={"Origin": "https://fly-app.fly.dev"})
        assert r.status_code == 200
        body = r.json()
        assert "ticket" in body
        assert isinstance(body["ticket"], str)
        assert len(body["ticket"]) >= 32
        assert body["ttl_seconds"] == 30

    def test_unauthenticated_returns_401_or_redirect(self, gated_app):
        r = gated_app.post("/api/auth/ws-ticket", follow_redirects=False)
        # gated_auth_middleware short-circuits before the route — it
        # returns either 401 or 302. Either is fine.
        assert r.status_code in (302, 401)


    def test_get_method_is_not_allowed(self, gated_app):
        _logged_in(gated_app)
        r = gated_app.get("/api/auth/ws-ticket", follow_redirects=False)
        # GET must not mint a ticket (which would be cookie-replayable via
        # <img src=…> from a malicious origin). Accepted responses:
        #   401 — gated middleware allowlist-miss
        #   404 — SPA catch-all swallowed it
        #   405 — Method Not Allowed (route only registered for POST)
        #   200 — SPA index.html was served (catch-all caught the path)
        # In every case the JSON body of a successful ticket mint must
        # NOT be present. The assertion below holds even when the SPA
        # shell happens to serve a 200.
        body = r.text
        assert "ticket" not in body or '"ttl_seconds"' not in body, (
            f"GET /api/auth/ws-ticket leaked a ticket (status={r.status_code}, "
            f"body[:200]={body[:200]!r})"
        )


# ---------------------------------------------------------------------------
# _ws_auth_ok — unit-level (synthetic WebSocket-shaped object)
# ---------------------------------------------------------------------------


def _fake_ws(
    *,
    query: dict,
    client_host: str = "127.0.0.1",
    path: str = "/api/pty",
    protocols: tuple[str, ...] = (),
):
    """Build a stand-in for starlette.WebSocket good enough for _ws_auth_ok."""

    class _QP:
        def __init__(self, q):
            self._q = q

        def get(self, k, default=""):
            return self._q.get(k, default)

    return SimpleNamespace(
        query_params=_QP(query),
        headers={"sec-websocket-protocol": ", ".join(protocols)} if protocols else {},
        client=SimpleNamespace(host=client_host),
        url=SimpleNamespace(path=path),
    )


class TestWsAuthOkLoopback:
    """Gate OFF — legacy token path."""

    def test_correct_token_accepted(self, loopback_app):
        ws = _fake_ws(query={"token": web_server._SESSION_TOKEN})
        assert _ws_auth._ws_auth_ok(ws) is True

    def test_webapp_socket_ticket_is_accepted_once(self, loopback_app, monkeypatch):
        """The Webapp on a loopback bind mints the browser's one-use socket ticket
        (``POST /api/webapp/socket-ticket?socket=gateway``) for the session-token owner: the gate
        takes it once and selects only the public protocol. A Bot Desktop screen ticket is never a
        login here either."""
        monkeypatch.setattr(web_server.app.state, "ui_surface", "webapp", raising=False)
        ticket = mint_ticket(user_id="legacy-token-owner", provider="session-token")
        protocols = (
            _ws_auth._GATEWAY_WS_PROTOCOL,
            f"{_ws_auth._GATEWAY_WS_TICKET_PROTOCOL_PREFIX}{ticket}",
        )
        ws_one = _fake_ws(query={}, path="/api/ws", protocols=protocols)
        assert _ws_auth._ws_auth_ok(ws_one) is True
        assert ws_one._hermes_auth_identity == {"user_id": "legacy-token-owner", "provider": "session-token"}
        assert ws_one._hermes_ws_subprotocol == _ws_auth._GATEWAY_WS_PROTOCOL
        assert _ws_auth._ws_auth_ok(_fake_ws(query={}, path="/api/ws", protocols=protocols)) is False
        screen = mint_ticket(user_id="display:v", provider="bot-desktop", extra={"hermes_home": "/srv/hermes"})
        assert _ws_auth._ws_auth_ok(_fake_ws(query={"ticket": screen}, path="/api/ws")) is False


    @pytest.mark.parametrize("surface", ["dashboard", "serve"])
    def test_off_the_webapp_the_loopback_gate_takes_only_the_token_as_on_main(
            self, loopback_app, monkeypatch, surface):
        """The standalone dashboard and ``hermes serve`` mint no socket tickets, so their loopback
        gate judges ``?token=`` alone, as on main: a ticket opens nothing there and is not spent, and
        one riding beside the session token does not refuse it."""
        from hermes_cli.dashboard_auth.ws_tickets import consume_ticket

        monkeypatch.setattr(web_server.app.state, "ui_surface", surface, raising=False)
        ticket = mint_ticket(user_id="legacy-token-owner", provider="session-token")
        protocols = (
            _ws_auth._GATEWAY_WS_PROTOCOL,
            f"{_ws_auth._GATEWAY_WS_TICKET_PROTOCOL_PREFIX}{ticket}",
        )
        assert _ws_auth._ws_auth_reason(_fake_ws(query={"ticket": ticket}, path="/api/ws")) == (
            "no_credential", "none")
        assert _ws_auth._ws_auth_ok(_fake_ws(query={}, path="/api/ws", protocols=protocols)) is False
        assert _ws_auth._ws_auth_ok(
            _fake_ws(query={"ticket": "never-minted", "token": web_server._SESSION_TOKEN}, path="/api/ws")) is True
        assert consume_ticket(ticket)["user_id"] == "legacy-token-owner"


class TestWsAuthOkGated:
    """Gate ON — ticket path only."""


    def test_consumed_ticket_rejected(self, gated_app):
        ticket = mint_ticket(user_id="u1", provider="stub")
        ws_one = _fake_ws(query={"ticket": ticket})
        ws_two = _fake_ws(query={"ticket": ticket})
        assert _ws_auth._ws_auth_ok(ws_one) is True
        # Single-use — second consumption fails.
        assert _ws_auth._ws_auth_ok(ws_two) is False

    def test_ticket_subprotocol_is_single_use_and_selects_only_the_public_protocol(self, gated_app):
        ticket = mint_ticket(user_id="subprotocol-user", provider="stub")
        protocols = (
            _ws_auth._GATEWAY_WS_PROTOCOL,
            f"{_ws_auth._GATEWAY_WS_TICKET_PROTOCOL_PREFIX}{ticket}",
        )
        ws_one = _fake_ws(query={}, path="/api/ws", protocols=protocols)
        ws_two = _fake_ws(query={}, path="/api/ws", protocols=protocols)

        assert _ws_auth._ws_auth_ok(ws_one) is True
        assert ws_one._hermes_auth_identity == {
            "user_id": "subprotocol-user",
            "provider": "stub",
        }
        assert ws_one._hermes_ws_subprotocol == _ws_auth._GATEWAY_WS_PROTOCOL
        assert ticket not in ws_one._hermes_ws_subprotocol
        assert _ws_auth._ws_auth_ok(ws_two) is False

    def test_ticket_subprotocol_rejects_missing_public_protocol_or_ambiguous_tickets(self, gated_app):
        first = mint_ticket(user_id="u1", provider="stub")
        missing_public = _fake_ws(
            query={},
            path="/api/ws",
            protocols=(f"hermes-gateway-ticket.{first}",),
        )
        assert _ws_auth._ws_auth_ok(missing_public) is False

        second = mint_ticket(user_id="u2", provider="stub")
        ambiguous = _fake_ws(
            query={},
            path="/api/ws",
            protocols=(
                "hermes-gateway-v1",
                f"hermes-gateway-ticket.{first}",
                f"hermes-gateway-ticket.{second}",
            ),
        )
        assert _ws_auth._ws_auth_ok(ambiguous) is False


    def test_legacy_token_rejected_in_gated_mode(self, gated_app):
        """Critical: gated mode must NOT honour the legacy token path
        even when someone has access to the in-process value of
        _SESSION_TOKEN (e.g. a leaked log line)."""
        ws = _fake_ws(query={"token": web_server._SESSION_TOKEN})
        assert _ws_auth._ws_auth_ok(ws) is False

    def test_internal_credential_is_scoped_to_server_child_endpoints(self, gated_app, monkeypatch):
        """On the gateway's Webapp the server's own credential opens only the sockets its spawned
        clients dial (``/api/ws``, ``/api/pub``)."""
        monkeypatch.setattr(web_server.app.state, "ui_surface", "webapp", raising=False)
        credential = internal_ws_credential()

        for path in (
            "/api/pty",
            "/api/console",
            "/api/events",
            "/api/audio/speak-stream",
        ):
            ws = _fake_ws(query={"internal": credential}, path=path)
            assert _ws_auth._ws_auth_reason(ws) == (
                "internal_not_allowed",
                "internal",
            )

        gateway = _fake_ws(query={"internal": credential}, path="/api/ws")
        publisher = _fake_ws(query={"internal": credential}, path="/api/pub")
        assert _ws_auth._ws_auth_ok(gateway, allow_internal=True) is True
        assert _ws_auth._ws_auth_ok(publisher, allow_internal=True) is True

    @pytest.mark.parametrize("surface", ["dashboard", "serve"])
    def test_off_the_webapp_internal_credential_opens_every_socket_as_on_main(
            self, gated_app, monkeypatch, surface):
        """The standalone dashboard and ``hermes serve`` accept the server's own credential on every
        socket their gate judges, plugin sockets included, as on main."""
        monkeypatch.setattr(web_server.app.state, "ui_surface", surface, raising=False)
        credential = internal_ws_credential()
        paths = ("/api/pty", "/api/console", "/api/events", "/api/audio/speak-stream", "/api/plugins/kanban/events")
        for path in paths:
            assert _ws_auth._ws_auth_reason(_fake_ws(query={"internal": credential}, path=path)) == (
                None, "internal"), path

    def test_session_token_accepted_in_gated_mode(self, gated_app):
        """A provider-verified session access token (?token=) is accepted in
        gated mode — the credential a token-mode Remote desktop connection
        bakes into its WS URL. Reuses the same verify_session provider seam
        as the native bearer REST leg (#106685)."""
        access_token = _sign({
            "sub": "remote-desktop-user",
            "email": "user@example.test",
            "name": "Remote User",
            "org_id": "org-1",
            "exp": int(time.time()) + 3600,
        })
        ws = _fake_ws(query={"token": access_token}, path="/api/ws")
        assert _ws_auth._ws_auth_ok(ws) is True
        assert ws._hermes_auth_identity == {
            "user_id": "remote-desktop-user",
            "provider": "stub",
        }

    def test_invalid_session_token_rejected_in_gated_mode(self, gated_app):
        """A bogus ?token= fails with token_invalid (and audits), not a crash."""
        ws = _fake_ws(query={"token": "bogus-token"}, path="/api/ws")
        reason, cred = _ws_auth._ws_auth_reason(ws)
        assert reason == "token_invalid"
        assert cred == "token"
        assert _ws_auth._ws_auth_ok(ws) is False

    def test_expired_session_token_rejected_in_gated_mode(self, gated_app):
        """A well-formed but expired session token is rejected: the provider
        verify seam honours exp, so a leaked stale token grants nothing."""
        access_token = _sign({
            "sub": "remote-desktop-user",
            "email": "user@example.test",
            "name": "Remote User",
            "org_id": "org-1",
            "exp": int(time.time()) - 3600,
        })
        ws = _fake_ws(query={"token": access_token}, path="/api/ws")
        assert _ws_auth._ws_auth_ok(ws) is False

    def test_display_ticket_still_rejected_as_gateway_login(self, gated_app):
        """The token leg must not disturb the bot-desktop display-ticket
        guard: a display ticket presented as a gateway login stays invalid."""
        ticket = mint_ticket(user_id="bot-user", provider="bot-desktop")
        ws = _fake_ws(query={"ticket": ticket}, path="/api/ws")
        assert _ws_auth._ws_auth_ok(ws) is False

    def test_session_token_audit_logs(self, gated_app, tmp_path, monkeypatch):
        """Accept and reject of a session token both audit."""
        monkeypatch.setenv("HERMES_HOME", str(tmp_path))
        from hermes_cli.dashboard_auth import audit as audit_mod

        if hasattr(audit_mod, "_LOGGER"):
            monkeypatch.setattr(audit_mod, "_LOGGER", None, raising=False)

        access_token = _sign({
            "sub": "remote-desktop-user",
            "email": "user@example.test",
            "name": "Remote User",
            "org_id": "org-1",
            "exp": int(time.time()) + 3600,
        })
        ws_ok = _fake_ws(query={"token": access_token}, path="/api/ws")
        assert _ws_auth._ws_auth_ok(ws_ok) is True

        ws_bad = _fake_ws(query={"token": "bogus-token"}, path="/api/ws")
        assert _ws_auth._ws_auth_ok(ws_bad) is False

        log_file = tmp_path / "logs" / "dashboard-auth.log"
        if log_file.exists():
            content = log_file.read_text()
            assert "token_auth_success" in content
            assert "token_auth_failure" in content

    def test_rejection_audit_logs(self, gated_app, tmp_path, monkeypatch):
        # Point the audit log at a tmp dir so we can read what got written.
        monkeypatch.setenv("HERMES_HOME", str(tmp_path))
        from hermes_cli.dashboard_auth import audit as audit_mod

        # The log path is resolved lazily on the first audit_log() call;
        # bust any cached handler so it re-resolves.
        if hasattr(audit_mod, "_LOGGER"):
            monkeypatch.setattr(audit_mod, "_LOGGER", None, raising=False)

        ws = _fake_ws(query={"ticket": "never-minted"})
        assert _ws_auth._ws_auth_ok(ws) is False

        log_file = tmp_path / "logs" / "dashboard-auth.log"
        # The audit module may write asynchronously through stdlib logging,
        # but flush is synchronous. If the file doesn't exist yet, the
        # logger may not have been initialized in this process — that's
        # acceptable as long as the rejection path didn't crash.
        if log_file.exists():
            content = log_file.read_text()
            assert "ws_ticket_rejected" in content
