"""Approvals config saves must re-emit session.info to live gateway sessions.

Regression for the desktop "YOLO toggle does nothing / flips back off" bug:
the settings page saves ``approvals.mode`` through REST ``PUT /api/config``
(and the raw editor through ``PUT /api/config/raw``), which wrote config.yaml
and emitted nothing. Enforcement follows the file immediately (the approval
gate re-reads config per command), but every live session's YOLO/approval
indicator repaints only on a ``session.info`` event, so the UI kept showing
stale bypass state, in the dangerous direction. The ``config.set`` RPC path
already re-emits after a mode flip; these tests pin the REST paths to the
same contract.
"""


import pytest


@pytest.fixture
def client(_isolate_hermes_home):
    try:
        from starlette.testclient import TestClient
    except ImportError:
        pytest.skip("fastapi/starlette not installed")
    from hermes_cli import web_server

    client = TestClient(web_server.app)
    client.headers[web_server._SESSION_HEADER_NAME] = web_server._SESSION_TOKEN
    return client


class TestGatewayBroadcastHelper:
    def test_broadcast_session_info_emits_for_live_sessions(self, _isolate_hermes_home, monkeypatch):
        """tui_gateway.server.broadcast_session_info walks _sessions and emits."""
        from tui_gateway import server

        emitted = []
        monkeypatch.setattr(
            server, "_emit_session_info_for_session",
            lambda sid, sess: emitted.append(sid),
        )
        monkeypatch.setattr(
            server, "_sessions",
            {"s1": {"agent": object()}, "s2": {"agent": object()}},
        )

        server.broadcast_session_info()

        assert sorted(emitted) == ["s1", "s2"]

    def test_approvals_slash_mirror_broadcasts(self, _isolate_hermes_home, monkeypatch):
        """/approvals <mode> through the slash worker persists config out of
        band; the mirror must repaint live sessions and the bare read-only
        form must not."""
        from tui_gateway import server

        calls = []
        monkeypatch.setattr(server, "broadcast_session_info", lambda: calls.append(True))

        session = {"agent": None}
        server._mirror_slash_side_effects("sid1", session, "/approvals off")
        assert calls, "/approvals <mode> writes approvals.mode and must broadcast"

        calls.clear()
        server._mirror_slash_side_effects("sid1", session, "/approvals")
        assert not calls, "bare /approvals only reads the mode"
