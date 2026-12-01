"""The desktop's sign-in and handoff reads are long-polls.

``GET /api/providers/oauth/{provider}/poll/{session}?wait=`` holds the request until the sign-in
leaves ``pending``; ``GET /api/providers/oauth/nous/handoff?since=&wait=`` holds it until the free
tier's handoff record changes. Both carry the handoff as fields (``guest_handoff.wire_status``) so
the desktop can name the apps that moved and the ones to reconnect. Driven through the real FastAPI
routes against the fake portal ``hermes auth upgrade`` is tested with.
"""

from __future__ import annotations

from fastapi.testclient import TestClient

from hermes_cli.web_server import app
from tests.hermes_cli.test_anon_upgrade import free_account, portal

client = TestClient(app)

__all__ = ["free_account", "portal"]  # fixtures imported from the CLI test module


def test_the_handoff_route_needs_the_session_token():
    assert client.get("/api/providers/oauth/nous/handoff").status_code == 401
