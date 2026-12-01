"""Approvals on a bridged tool session: redaction, forced deny, error logging and cancel admission.

The real ``tui_gateway.server_requests`` runs here. Only its frame sink, the approval queue hooks
and the session record are replaced.
"""

from __future__ import annotations

import json
import logging

import pytest

from tools import approval
from tui_gateway import server, server_requests

SID = "bridged-sid"
SESSION_KEY = "bridged-key"
REQUEST_ID = "req-1"
SECRET = "ghp_" + "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8"


class _Proc:
    def poll(self):
        return None


class _Client:
    """A live peer: not stdio, not the detached sentinel, not closed."""

    _closed = False

    def write(self, frame):
        pass


class _Queue:
    """What the approval queue was told, in order."""

    def __init__(self):
        self.resolved = []
        self.withdrawn = []


@pytest.fixture
def bridged(monkeypatch):
    client = _Client()
    frames, emitted = [], []
    queue = _Queue()
    session = {
        "session_key": SESSION_KEY,
        "running": True,
        "transport": client,
        "_rust_turn_stage": {"tool_bridge": True, "tool_proc": _Proc()},
    }
    monkeypatch.setattr(server, "_sessions", {SID: session})
    monkeypatch.setattr(server_requests, "_write", frames.append)
    monkeypatch.setattr(server_requests, "_emit", lambda event, sid, payload: emitted.append((event, payload)))
    monkeypatch.setattr(server_requests, "_answerable", lambda sid: True)
    monkeypatch.setattr(approval, "resolve_gateway_approval",
                        lambda key, choice, **kw: queue.resolved.append((key, choice, kw)))
    monkeypatch.setattr(approval, "withdraw_gateway_approval",
                        lambda key, rid, cause: queue.withdrawn.append((key, rid, cause)))
    monkeypatch.setattr(approval, "register_gateway_settle", lambda key, rid, settle: True)
    server_requests.reset_for_tests()
    yield session, client, frames, emitted, queue
    server_requests.reset_for_tests()


def _ask(**data):
    server._emit_approval_request(SID, {"request_id": REQUEST_ID, "command": "ls", "description": "", **data})


def _answer(frames, client, **body):
    (request,) = (f for f in frames if f.get("method") == "approval")
    return server_requests.resolve_response({"jsonrpc": "2.0", "id": request["id"], **body}, client)


def test_secret_never_reaches_the_client_frame(bridged):
    _, _, frames, emitted, _ = bridged
    command = f"curl -H 'Authorization: Bearer {SECRET}' https://example.invalid"
    _ask(command=command, description=f"uses token {SECRET}")

    assert [f["method"] for f in frames] == ["approval"]
    assert SECRET not in json.dumps([frames, emitted])


def test_choice_outside_the_offered_set_is_denied(bridged):
    _, client, frames, _, queue = bridged
    _ask(allow_session=False)

    assert frames[0]["params"]["choices"] == ["once", "deny"]
    assert _answer(frames, client, result={"choice": "always"})
    assert [(key, choice) for key, choice, _ in queue.resolved] == [(SESSION_KEY, "deny")]


def test_error_answer_leaves_no_secret_in_logs(bridged, caplog):
    _, client, frames, _, queue = bridged
    _ask()

    with caplog.at_level(logging.DEBUG, logger="tui_gateway.server_requests"):
        assert _answer(frames, client, error={"code": -32000, "message": f"failed with {SECRET}"})

    assert caplog.records
    assert SECRET not in "\n".join(r.getMessage() for r in caplog.records)
    assert queue.withdrawn and not queue.resolved


def test_cancelled_turn_is_not_asked_and_the_queue_entry_is_withdrawn(bridged):
    session, _, frames, emitted, queue = bridged
    session["_turn_cancel_requested"] = True
    _ask()

    assert frames == [] and emitted == []
    assert [(key, rid) for key, rid, _ in queue.withdrawn] == [(SESSION_KEY, REQUEST_ID)]
    assert queue.resolved == []
    assert server_requests.open_requests(SID) == []
