"""google-workspace setup.py --services narrows consent and the --check scope report."""

from __future__ import annotations

import importlib.util
import json
import sys
from datetime import datetime, timedelta
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import pytest

Flow = pytest.importorskip("google_auth_oauthlib.flow").Flow

SETUP_PATH = (
    Path(__file__).resolve().parents[2]
    / "skills/productivity/google-workspace/scripts/setup.py"
)
CALENDAR = "https://www.googleapis.com/auth/calendar"
GMAIL_READ = "https://www.googleapis.com/auth/gmail.readonly"


@pytest.fixture()
def setup_module(monkeypatch, tmp_path):
    monkeypatch.syspath_prepend(str(SETUP_PATH.parent))
    spec = importlib.util.spec_from_file_location("google_workspace_setup_services", SETUP_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    for name, filename in (
        ("TOKEN_PATH", "google_token.json"),
        ("CLIENT_SECRET_PATH", "google_client_secret.json"),
        ("PENDING_AUTH_PATH", "google_oauth_pending.json"),
    ):
        monkeypatch.setattr(module, name, tmp_path / filename)
    monkeypatch.setattr(module, "_ensure_deps", lambda: None)
    module.CLIENT_SECRET_PATH.write_text(json.dumps({"installed": {
        "client_id": "test-client.apps.googleusercontent.com",
        "client_secret": "test-secret",
        "auth_uri": "https://accounts.google.com/o/oauth2/auth",
        "token_uri": "https://oauth2.googleapis.com/token",
    }}), encoding="utf-8")
    return module


def _run(module, monkeypatch, *argv):
    monkeypatch.setattr(sys, "argv", ["setup.py", *argv])
    module.main()


def _auth_url_scopes(module, monkeypatch, capsys, services):
    _run(module, monkeypatch, "--auth-url", "--services", services)
    url = capsys.readouterr().out.strip().splitlines()[-1]
    return url, parse_qs(urlparse(url).query)["scope"][0].split()


def test_services_calendar_requests_calendar_scopes_only(setup_module, monkeypatch, capsys):
    _, scopes = _auth_url_scopes(setup_module, monkeypatch, capsys, "calendar")

    assert scopes == [CALENDAR]


@pytest.mark.parametrize(
    ("granted", "missing"),
    [([GMAIL_READ, CALENDAR], []), ([CALENDAR], [GMAIL_READ])],
)
def test_check_reports_missing_against_requested_services(
    setup_module, monkeypatch, capsys, granted, missing
):
    url, _ = _auth_url_scopes(setup_module, monkeypatch, capsys, "email,calendar")
    state = parse_qs(urlparse(url).query)["state"][0]

    def fake_fetch_token(self, **kwargs):
        expiry = datetime.utcnow() + timedelta(hours=1)
        self.oauth2session.token = {
            "access_token": "access",
            "refresh_token": "refresh",
            "expires_at": expiry.timestamp(),
            "scope": granted,
        }

    monkeypatch.setattr(Flow, "fetch_token", fake_fetch_token)
    callback = f"http://localhost:1/?state={state}&code=c&scope={'+'.join(granted)}"
    _run(setup_module, monkeypatch, "--auth-code", callback)
    capsys.readouterr()

    token = json.loads(setup_module.TOKEN_PATH.read_text(encoding="utf-8"))
    token["expiry"] = (datetime.utcnow() + timedelta(hours=1)).isoformat() + "Z"
    setup_module.TOKEN_PATH.write_text(json.dumps(token), encoding="utf-8")

    assert setup_module.check_auth() is True
    output = capsys.readouterr().out
    if missing:
        assert "partial" in output
        assert [line.strip("- ").strip() for line in output.splitlines() if line.startswith("  - ")] == missing
    else:
        assert "partial" not in output
