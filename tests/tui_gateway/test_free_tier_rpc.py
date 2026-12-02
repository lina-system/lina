"""``free_tier.status`` (pull) and ``free_tier.challenge_result``, driven through the registered RPC
handlers against a connectors guest (the fake account service in ``tests.hermes_cli.anon_portal``)."""

from __future__ import annotations

import pytest

import tui_gateway.server as srv
from hermes_cli import anon_auth
from tests.hermes_cli.anon_portal import install_portal


def _call(method: str, params: dict | None = None) -> dict:
    return srv._methods[method](1, params or {})["result"]


@pytest.fixture
def nas(tmp_path, monkeypatch):
    """The fake account service."""
    return install_portal(monkeypatch, tmp_path)


@pytest.fixture
def guest(nas, monkeypatch):
    """A connectors guest."""
    return anon_auth.ensure_portal_identity(explicit=True)


def test_status_carries_the_pending_browser_challenge_and_drops_it_once_cleared(guest):
    """A client that connects after the ``free_tier.challenge`` event still learns there is a
    window to open; once the challenge is worked, the field is gone."""
    from hermes_cli import anon_challenge
    assert "challenge" not in _call("free_tier.status")

    challenge = anon_challenge.BrowserChallenge(
        "https://portal.example.test/challenge?code=t", True, 600, 2, "A quick check first.")
    anon_challenge._record(challenge, new_attempt=False)
    try:
        assert _call("free_tier.status")["challenge"] == challenge.as_payload()
    finally:
        anon_challenge._clear_pending()
    assert "challenge" not in _call("free_tier.status")


def test_window_outcomes_are_scoped_and_do_not_grant_auth(guest, tmp_path):
    from hermes_cli import anon_challenge
    from hermes_constants import set_hermes_home_override, reset_hermes_home_override
    a = anon_challenge.BrowserChallenge("https://portal.example.test/challenge?code=a", True, 600, 2, "check")
    b = anon_challenge.BrowserChallenge("https://portal.example.test/challenge?code=b", False, 600, 2, "check")
    anon_challenge._record(a, new_attempt=False)
    scope = set_hermes_home_override(tmp_path / "secondary")
    try:
        anon_challenge._record(b, new_attempt=False)
        assert not anon_challenge.record_host_outcome(a.url, 0, "done")
        assert anon_challenge.pending_challenge()["url"] == b.url
    finally:
        reset_hermes_home_override(scope)
    assert _call("free_tier.status")["challenge"]["url"] == a.url
    assert _call("free_tier.challenge_result", {"url": a.url, "outcome": "error"}) == {"accepted": True}
    assert _call("free_tier.status")["challenge"]["url"] == a.url


def test_status_without_an_identity_is_a_pure_read(nas):
    """The desktop polls ``free_tier.status`` every status round; a poll must never create the identity."""
    status = _call("free_tier.status")
    assert status["has_guest"] is False
    assert nas.calls == []

