"""End-to-end behavioural tests for the dashboard auth gate.

Uses ``StubAuthProvider`` so the OAuth round trip can complete in-process
without any external IDP.  Exercises:

  * `/` redirects to /login when no cookie present
  * `/api/auth/providers` is the public bootstrap endpoint
  * `/login` renders HTML listing all providers
  * /assets/* still passes through unauthenticated
  * Full /auth/login → /auth/callback → / round trip with the stub
  * Invalid / missing cookies return 401 (api) or 302 (html)
  * Zero-providers + gate-on fails closed
"""
from __future__ import annotations

import json

import pytest

from fastapi.testclient import TestClient

from hermes_cli import web_server
from hermes_cli.dashboard_auth import clear_providers, register_provider
from hermes_cli.dashboard_auth.cookies import SESSION_AT_COOKIE
from tests.hermes_cli.conftest_dashboard_auth import StubAuthProvider


@pytest.fixture
def gated_app():
    """Configure web_server.app for gated mode + register the stub provider."""
    clear_providers()
    register_provider(StubAuthProvider())
    prev_host = getattr(web_server.app.state, "bound_host", None)
    prev_port = getattr(web_server.app.state, "bound_port", None)
    prev_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.bound_host = "fly-app.fly.dev"
    web_server.app.state.bound_port = 443
    web_server.app.state.auth_required = True
    # Use https base_url so cookies pick up Secure flag and host_header
    # matches the bound interface.
    client = TestClient(web_server.app, base_url="https://fly-app.fly.dev")
    yield client
    clear_providers()
    web_server.app.state.bound_host = prev_host
    web_server.app.state.bound_port = prev_port
    web_server.app.state.auth_required = prev_required


# ---------------------------------------------------------------------------
# Allowlist (public) routes
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "next_value",
    [
        "<script>alert(1)</script>",
        "javascript:alert(1)",
        "../../etc/passwd",
        "canary\r\nSet-Cookie: injected=1",
    ],
)
def test_empty_provider_login_page_is_safe_through_real_route(
    gated_app, next_value
):
    clear_providers()

    response = gated_app.get("/login", params={"next": next_value})

    assert response.status_code == 200
    assert "text/html" in response.headers["content-type"]
    assert "no-store" in response.headers["cache-control"]
    assert "Sign-in unavailable" in response.text
    assert "username/password provider" in response.text
    assert "OAuth provider" in response.text
    assert "--insecure" not in response.text
    assert next_value not in response.text


# ---------------------------------------------------------------------------
# OAuth round trip
# ---------------------------------------------------------------------------




def _complete_stub_login(client) -> None:
    """Walk the stub OAuth round trip so ``client`` carries a valid session.

    TestClient persists Set-Cookie across calls, so after this returns the
    client's cookie jar holds ``hermes_session_at`` / ``hermes_session_rt``
    and subsequent gated requests authenticate.
    """
    r1 = client.get("/auth/login?provider=stub", follow_redirects=False)
    assert r1.status_code == 302
    state = r1.headers["location"].split("state=")[1]
    r2 = client.get(
        f"/auth/callback?code=stub_code&state={state}",
        follow_redirects=False,
    )
    assert r2.status_code == 302


def _proxied_gate(monkeypatch, surface: str | None) -> TestClient:
    """Gated all-interfaces bind reached through a proxy that is not in ``trusted_proxies``, with
    no ``public_url``: the server sees ``http://127.0.0.1:9119`` whatever URL the browser addressed.
    *surface* is the app's ``ui_surface`` (``None``: the standalone dashboard, as on main)."""
    monkeypatch.delenv("HERMES_DASHBOARD_PUBLIC_URL", raising=False)
    clear_providers()
    register_provider(StubAuthProvider())
    for key, value in (("bound_host", "0.0.0.0"), ("bound_port", 9119), ("auth_required", True),
                       ("trusted_public_hosts", frozenset())):
        monkeypatch.setattr(web_server.app.state, key, value, raising=False)
    for key in ("ui_surface", "listener_public_url", "webapp_home"):
        if hasattr(web_server.app.state, key):
            monkeypatch.delattr(web_server.app.state, key)
    if surface is not None:
        monkeypatch.setattr(web_server.app.state, "ui_surface", surface, raising=False)
        monkeypatch.setattr(web_server.app.state, "listener_public_url", "", raising=False)
    return TestClient(web_server.app, base_url="http://127.0.0.1:9119")


@pytest.fixture
def proxied_gated_webapp(monkeypatch):
    """The gateway's Webapp behind the sign-in gate, reached through such a proxy."""
    yield _proxied_gate(monkeypatch, "webapp")
    clear_providers()


@pytest.fixture
def proxied_gated_dashboard(monkeypatch):
    """The standalone ``hermes dashboard`` behind the sign-in gate, reached through such a proxy."""
    yield _proxied_gate(monkeypatch, None)
    clear_providers()


def test_webapp_cookie_write_trusts_the_browsers_same_origin_verdict_behind_a_proxy(
        proxied_gated_webapp):
    """The server's own URL cannot name the browser-facing origin behind such a proxy, so
    the browser's unforgeable ``Sec-Fetch-Site`` decides: the Webapp's own page may write
    with its cookie session, a sibling or foreign page may not."""
    _complete_stub_login(proxied_gated_webapp)

    own_page = proxied_gated_webapp.post("/api/auth/ws-ticket", headers={
        "Origin": "https://dash.example.com", "Sec-Fetch-Site": "same-origin"})
    assert own_page.status_code == 200, own_page.text

    for origin, fetch_site in (("https://evil.example", "cross-site"),
                               ("https://blog.example.com", "same-site")):
        forged = proxied_gated_webapp.post("/api/auth/ws-ticket", headers={
            "Origin": origin, "Sec-Fetch-Site": fetch_site})
        assert forged.status_code == 403, (fetch_site, forged.text)
        # Behind a reverse proxy the fix is the public URL the Webapp's listener reads.
        assert "webapp.public_url" in forged.text and "dashboard.public_url" not in forged.text


def test_webapp_sign_out_from_another_origin_is_refused(proxied_gated_webapp):
    """On the Webapp a cookie sign-out is a cookie write like any other: a sibling page cannot
    sign the browser out."""
    _complete_stub_login(proxied_gated_webapp)

    out = proxied_gated_webapp.post("/auth/logout", headers={
        "Origin": "https://blog.example.com", "Sec-Fetch-Site": "same-site"}, follow_redirects=False)

    assert out.status_code == 403, out.text


def test_dashboard_page_writes_behind_a_host_rewriting_http_proxy_are_admitted_as_on_main(
        proxied_gated_dashboard):
    """With the Webapp off, the gated ``hermes dashboard`` keeps main's rule for cookie writes: the
    origin check belongs to the Webapp's listener. Behind a plain-HTTP proxy that forwards with the
    upstream's Host and no ``dashboard.public_url``, the browser sends no Fetch Metadata and only
    ``Origin: http://dash.lan``; the dashboard's own page still writes and signs out."""
    _complete_stub_login(proxied_gated_dashboard)

    write = proxied_gated_dashboard.post("/api/auth/ws-ticket", headers={"Origin": "http://dash.lan"})
    assert write.status_code == 200, write.text

    out = proxied_gated_dashboard.post("/auth/logout", headers={"Origin": "http://dash.lan"},
                                       follow_redirects=False)
    assert out.status_code == 302, out.text


def test_login_non_interactive_provider_returns_404_not_500(gated_app):
    """Regression: a token-only provider (drain) has no login flow, so
    /auth/login?provider=drain-secret must 404 (not 500 on start_login) and it
    must not appear in the /api/auth/providers bootstrap.
    """
    import secrets

    import plugins.dashboard_auth.drain as drain_plugin

    register_provider(
        drain_plugin.DrainSecretProvider(secret=secrets.token_urlsafe(48))
    )

    r = gated_app.get(
        "/auth/login?provider=drain-secret&next=%2F", follow_redirects=False
    )
    assert r.status_code == 404, (
        f"drain-secret login should 404, not 500: {r.status_code} {r.text}"
    )

    bootstrap = gated_app.get("/api/auth/providers")
    assert bootstrap.status_code == 200
    names = {p["name"] for p in bootstrap.json()["providers"]}
    assert "drain-secret" not in names
    assert "stub" in names


def test_callback_invalid_code_returns_400(gated_app):
    r1 = gated_app.get("/auth/login?provider=stub", follow_redirects=False)
    state = r1.headers["location"].split("state=")[1]
    r2 = gated_app.get(
        f"/auth/callback?code=BAD_CODE&state={state}",
        follow_redirects=False,
    )
    assert r2.status_code == 400


# ---------------------------------------------------------------------------
# Cookie validation
# ---------------------------------------------------------------------------


def test_invalid_cookie_returns_401_on_api(gated_app):
    gated_app.cookies.set(SESSION_AT_COOKIE, "garbage-not-a-real-token")
    r = gated_app.get("/api/sessions")
    assert r.status_code == 401


def test_bearer_401_audits_client_facing_reason(gated_app, tmp_path):
    """A rejected app bearer is a 401 the operator can see in the audit log.

    The reason written to disk is the same reason returned to the client.
    The bearer value itself must not appear in the log.
    """
    bearer = "stale-app-bearer-do-not-log"
    response = gated_app.post(
        "/api/auth/ws-ticket",
        headers={"Authorization": f"Bearer {bearer}"},
    )
    assert response.status_code == 401
    body = response.json()
    assert body["reason"] == "invalid_or_expired_session"

    log_path = tmp_path / "hermes_test" / "logs" / "dashboard-auth.log"
    raw = log_path.read_text(encoding="utf-8")
    assert bearer not in raw
    rejected = [
        event
        for line in raw.splitlines()
        if line.strip()
        for event in [json.loads(line)]
        if event.get("event") == "session_rejected"
    ]
    assert rejected, raw
    latest = rejected[-1]
    assert latest["reason"] == body["reason"]
    assert latest["path"] == "/api/auth/ws-ticket"
    assert latest.get("ip")




# ---------------------------------------------------------------------------
# Identity probe
# ---------------------------------------------------------------------------


def test_api_auth_me_returns_session_after_login(gated_app):
    r1 = gated_app.get("/auth/login?provider=stub", follow_redirects=False)
    state = r1.headers["location"].split("state=")[1]
    gated_app.get(
        f"/auth/callback?code=stub_code&state={state}",
        follow_redirects=False,
    )
    r = gated_app.get("/api/auth/me")
    assert r.status_code == 200
    body = r.json()
    assert body["user_id"] == "stub-user-1"
    assert body["email"] == "stub@example.test"
    assert body["display_name"] == "Stub User"
    assert body["provider"] == "stub"
    assert body["org_id"] == "stub-org-1"
    assert "expires_at" in body


def test_api_auth_me_requires_auth(gated_app):
    # No cookies.
    r = gated_app.get("/api/auth/me")
    assert r.status_code == 401


# ---------------------------------------------------------------------------
# Loopback-mode identity probe (GH #66223)
# ---------------------------------------------------------------------------


@pytest.fixture
def loopback_app():
    """Configure web_server.app for loopback mode (auth_required=False).

    Mirrors ``gated_app`` but flips the gate off and clears ``bound_host``
    so the host-header check doesn't reject the TestClient's requests.
    """
    clear_providers()
    prev_host = getattr(web_server.app.state, "bound_host", None)
    prev_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.bound_host = None
    web_server.app.state.auth_required = False
    client = TestClient(web_server.app, base_url="http://127.0.0.1")
    yield client
    clear_providers()
    web_server.app.state.bound_host = prev_host
    web_server.app.state.auth_required = prev_required


def test_api_auth_me_returns_loopback_identity_with_valid_token(loopback_app):
    """Regression for GH #66223.

    In loopback mode there is no OAuth ``Session``, but the legacy
    ``auth_middleware`` has already validated the ephemeral
    ``_SESSION_TOKEN``.  The handler must return a minimal identity so
    the SPA can resolve its boot state instead of spinning on a 401.
    """
    token = web_server._SESSION_TOKEN
    r = loopback_app.get(
        "/api/auth/me",
        headers={"Authorization": f"Bearer {token}"},
    )
    assert r.status_code == 200, (
        f"Expected 200 with a valid token in loopback mode, "
        f"got {r.status_code}: {r.text}"
    )
    body = r.json()
    assert body["provider"] == "loopback"
    assert body["user_id"] == "local"
    assert "display_name" in body
    assert "email" in body
    assert "org_id" in body
    assert "expires_at" in body


def test_api_auth_me_still_rejects_missing_token_in_loopback(loopback_app):
    """Security boundary (GH #66223): without a valid token the endpoint
    must still 401 even in loopback mode."""
    r = loopback_app.get("/api/auth/me")
    assert r.status_code == 401


# ---------------------------------------------------------------------------
# Multi-provider verify: a ProviderError from one provider must not abort the
# chain when another provider can verify the token.
# ---------------------------------------------------------------------------


class _UnreachableProvider(StubAuthProvider):
    """A provider whose IDP is unreachable: verify_session always raises.

    Models the real-world bug — a self-hosted-OIDC session hits the ``nous``
    provider first, which tries to reach Nous Portal's JWKS; if that's
    unreachable ``nous`` raises ProviderError. The gate must keep trying the
    remaining providers rather than 503-ing the whole request.
    """

    name = "unreachable"
    display_name = "Unreachable IdP (test only)"

    def verify_session(self, *, access_token: str):
        from hermes_cli.dashboard_auth.base import ProviderError

        raise ProviderError("simulated: IDP/JWKS unreachable")

    def refresh_session(self, *, refresh_token: str):
        from hermes_cli.dashboard_auth.base import ProviderError

        raise ProviderError("simulated: IDP/JWKS unreachable")


@pytest.fixture
def _gated_state():
    """Bare gated app-state setup WITHOUT registering any provider, so each
    test controls provider registration order itself. Yields a factory that
    builds the TestClient after providers are registered."""
    clear_providers()
    prev_host = getattr(web_server.app.state, "bound_host", None)
    prev_port = getattr(web_server.app.state, "bound_port", None)
    prev_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.bound_host = "fly-app.fly.dev"
    web_server.app.state.bound_port = 443
    web_server.app.state.auth_required = True

    def _client() -> TestClient:
        return TestClient(web_server.app, base_url="https://fly-app.fly.dev")

    yield _client
    clear_providers()
    web_server.app.state.bound_host = prev_host
    web_server.app.state.bound_port = prev_port
    web_server.app.state.auth_required = prev_required




def test_all_providers_unreachable_returns_503(_gated_state):
    """If NO provider can verify the token AND at least one was unreachable,
    surface 503 (transient outage) rather than forcing a needless re-login."""
    register_provider(_UnreachableProvider())
    client = _gated_state()
    # Any non-empty cookie — the unreachable provider raises before parsing.
    client.cookies.set(SESSION_AT_COOKIE, "some-opaque-token")
    r = client.get("/api/auth/me")
    assert r.status_code == 503
    assert "unreachable" in r.text.lower()
