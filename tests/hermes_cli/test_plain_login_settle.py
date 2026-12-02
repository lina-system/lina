"""Every plain device login that saves a Nous account over the free tier prints what the guest
handoff moved. Driven against the fake portal ``hermes auth upgrade`` is tested with.
"""

from __future__ import annotations

from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest

from hermes_cli import anon_auth, auth_nous
from tests.hermes_cli.test_anon_upgrade import EMAIL, INFERENCE, PORTAL, REFRESH_TOKEN, _jwt, portal

__all__ = ["portal"]


def _account() -> dict:
    return {"access_token": _jwt(sub="nas_user:9", client_id="hermes-cli", account_tier="free", email=EMAIL),
            "refresh_token": REFRESH_TOKEN, "portal_base_url": PORTAL, "inference_base_url": INFERENCE,
            "client_id": "hermes-cli", "expires_in": 900,
            "expires_at": (datetime.now(UTC) + timedelta(minutes=15)).isoformat()}


def _auth_add(monkeypatch):
    from hermes_cli import auth_commands
    auth_commands._nous_oauth_login(SimpleNamespace(timeout=None, no_browser=True))


def _tool_login(monkeypatch):
    from hermes_cli import nous_subscription
    monkeypatch.setattr(nous_subscription, "_confirm", lambda prompt: True)
    assert nous_subscription._run_nous_portal_login_only(capability="Web search") is True


@pytest.mark.parametrize("surface", [_auth_add, _tool_login], ids=["auth add nous", "tool setup login"])
def test_the_terminal_sign_in_prints_what_moved(portal, monkeypatch, capsys, surface):
    from hermes_cli import auth
    anon_auth.ensure_portal_identity(explicit=True)
    portal.claim_reply = {**portal.claim_reply, "connectors": {
        "kind": "moved", "moved_toolkits": ["gmail"], "dropped_toolkits": ["slack"]}}
    monkeypatch.setattr(auth, "_nous_device_code_login", lambda **kw: _account())
    monkeypatch.setattr(auth_nous, "_nous_device_code_login", lambda **kw: _account())

    surface(monkeypatch)

    out = capsys.readouterr().out
    assert f"Your apps moved to {EMAIL}: Gmail." in out
    assert f"Reconnect in {EMAIL}: Slack." in out
