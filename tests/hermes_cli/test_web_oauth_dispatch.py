"""The dashboard OAuth dispatcher (hermes_cli.web_routers.oauth / web_server_oauth): start routes,
pollers, profile scoping and status cards. The Anthropic dashboard flow was removed because Hermes
must not mint subscription OAuth tokens from an unattended HTTP endpoint; a provider added without
an explicit flow gets a clean error instead of silently launching another provider's OAuth.
"""
from unittest.mock import patch

import httpx
from fastapi.testclient import TestClient

from hermes_cli.web_server import _SESSION_TOKEN, app
import hermes_cli.web_routers.oauth as _rt_oauth
import hermes_cli.web_server_oauth as _web_server_oauth

client = TestClient(app)
HEADERS = {"X-Hermes-Session-Token": _SESSION_TOKEN}


def _make_profile_home(tmp_path, monkeypatch, profile="coder"):
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    profile_home = tmp_path / "profiles" / profile
    profile_home.mkdir(parents=True)
    (profile_home / "config.yaml").write_text("{}\n")  # identity marker: a bare dir is not a profile
    return profile_home


def _fake_nous_device_data():
    return {
        "device_code": "device-code",
        "user_code": "NOUS-1234",
        "verification_uri": "https://portal.nousresearch.com/device",
        "verification_uri_complete": (
            "https://portal.nousresearch.com/device?user_code=NOUS-1234"
        ),
        "expires_in": 600,
        "interval": 5,
    }


def _invoke_scope_refusal():
    request = httpx.Request("POST", "https://portal.nousresearch.com/oauth/device/code")
    response = httpx.Response(
        400,
        json={
            "error": "invalid_scope",
            "error_description": "unsupported scope inference:invoke",
        },
        request=request,
    )
    return httpx.HTTPStatusError("invalid scope", request=request, response=response)


def test_oauth_provider_status_uses_profile_query(tmp_path, monkeypatch):
    from hermes_constants import get_hermes_home

    profile_home = _make_profile_home(tmp_path, monkeypatch)
    observed_homes = []

    def fake_status():
        observed_homes.append(get_hermes_home())
        return {"logged_in": False, "source": None}

    fake_catalog = ({
        "id": "fake-oauth",
        "name": "Fake OAuth",
        "flow": "pkce",
        "cli_command": "hermes auth add fake-oauth",
        "docs_url": "https://example.com",
        "status_fn": fake_status,
    },)
    monkeypatch.setattr(_web_server_oauth, "_OAUTH_PROVIDER_CATALOG", fake_catalog)

    resp = client.get("/api/providers/oauth?profile=coder", headers=HEADERS)

    assert resp.status_code == 200, resp.text
    assert observed_homes == [profile_home]


def test_oauth_session_cannot_be_polled_or_cancelled_from_another_profile(
    tmp_path, monkeypatch
):
    """A named-profile OAuth session must reject default-profile retargeting."""

    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    (tmp_path / "profiles" / "worker").mkdir(parents=True)
    (tmp_path / "profiles" / "worker" / "config.yaml").write_text("{}\n")  # identity marker
    session_id, _session = _rt_oauth._new_oauth_session(
        "nous", "device_code", profile="worker"
    )
    try:
        poll_resp = client.get(
            f"/api/providers/oauth/nous/poll/{session_id}",
            headers=HEADERS,
        )
        assert poll_resp.status_code == 400, poll_resp.text
        assert "profile" in poll_resp.text.lower()

        cancel_resp = client.delete(
            f"/api/providers/oauth/sessions/{session_id}",
            headers=HEADERS,
        )
        assert cancel_resp.status_code == 400, cancel_resp.text
        assert "profile" in cancel_resp.text.lower()
        assert session_id in _web_server_oauth._oauth_sessions

        correct_poll = client.get(
            f"/api/providers/oauth/nous/poll/{session_id}?profile=worker",
            headers=HEADERS,
        )
        assert correct_poll.status_code == 200, correct_poll.text

        correct_cancel = client.delete(
            f"/api/providers/oauth/sessions/{session_id}?profile=worker",
            headers=HEADERS,
        )
        assert correct_cancel.status_code == 200, correct_cancel.text
    finally:
        _web_server_oauth._oauth_sessions.pop(session_id, None)






def test_accounts_offers_every_oauth_provider_from_catalog():
    """PARITY CONTRACT: every accounts-tab provider in the unified catalog (the
    `hermes model` universe) must be offered by /api/providers/oauth. This keeps
    the desktop Accounts tab in lockstep with the CLI picker — no provider the
    CLI can sign into may be missing from the GUI.
    """
    from hermes_cli.provider_catalog import provider_catalog

    resp = client.get("/api/providers/oauth", headers=HEADERS)
    assert resp.status_code == 200, resp.text
    offered = {p["id"] for p in resp.json()["providers"]}
    for d in provider_catalog():
        if d.tab == "accounts":
            assert d.slug in offered, (
                f"{d.slug} is an accounts-tab provider in `hermes model` but is "
                f"missing from the desktop Accounts tab (/api/providers/oauth)"
            )






def test_external_oauth_disconnect_rejected_before_auth_mutation(monkeypatch):
    """DELETE must not pretend to remove credentials owned by another CLI."""
    from hermes_cli import auth as auth_mod

    def fail_clear_provider_auth(provider_id=None):
        raise AssertionError("external providers must not reach clear_provider_auth")

    monkeypatch.setattr(auth_mod, "clear_provider_auth", fail_clear_provider_auth)

    resp = client.delete("/api/providers/oauth/qwen-oauth", headers=HEADERS)
    assert resp.status_code == 400, resp.text


def test_status_falls_through_to_generic_dispatcher_for_catalog_only_provider():
    """Accounts-tab providers with no hardcoded branch reflect REAL status.

    Providers appended to the Accounts tab from the unified provider_catalog()
    carry status_fn=None and may have no explicit branch in
    _resolve_provider_status. Before the fallthrough they rendered permanently
    logged-out; now they dispatch to hermes_cli.auth.get_auth_status (the
    canonical slug dispatcher) so membership AND status both auto-extend.
    """

    fake_status = {
        "logged_in": True,
        "provider": "some-future-oauth",
        "name": "Future OAuth Provider",
        "access_token": "sk-future-secret-token-xyz",
        "expires_at": "2026-12-01T00:00:00Z",
        "has_refresh_token": True,
    }
    with patch("hermes_cli.auth.get_auth_status", return_value=fake_status):
        out = _rt_oauth._resolve_provider_status("some-future-oauth", None)

    assert out["logged_in"] is True
    assert out["source"] == "some-future-oauth"
    assert out["source_label"] == "Future OAuth Provider"
    # Token is previewed, never returned whole.
    assert out["token_preview"] and "sk-future-secret-token-xyz" not in out["token_preview"]
    assert out["expires_at"] == "2026-12-01T00:00:00Z"
    assert out["has_refresh_token"] is True


def test_qwen_status_card_carries_the_getter_expiry_token_and_auth_file():
    """The Qwen card reads the keys get_qwen_auth_status actually returns."""
    from datetime import datetime

    expires_at_ms = 1_790_541_000_123
    qwen_status = {
        "logged_in": True, "auth_file": "/home/u/.qwen/oauth_creds.json", "source": "qwen-cli",
        "api_key": "qwen-access-token-secret-xyz", "expires_at_ms": expires_at_ms,
    }
    with patch("hermes_cli.auth.get_qwen_auth_status", return_value=qwen_status):
        out = _rt_oauth._resolve_provider_status("qwen-oauth", None)

    assert out["logged_in"] is True
    # Same wire shape as the other cards: an ISO string with an offset, same instant.
    assert isinstance(out["expires_at"], str)
    expires_at = datetime.fromisoformat(out["expires_at"])
    assert expires_at.tzinfo is not None
    assert round(expires_at.timestamp() * 1000) == expires_at_ms
    assert out["source_label"] == "/home/u/.qwen/oauth_creds.json"
    assert out["token_preview"] and "qwen-access-token-secret-xyz" not in out["token_preview"]
