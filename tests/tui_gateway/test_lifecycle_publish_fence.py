"""A bridged tool callback runs under a publish guard that refuses once Stop lands.

Contracts: a refused guard writes no frame from ``_emit``, and Stop landing
between the two publications of ``_on_tool_start`` leaves no per-call state
behind (nothing would ever pop it, because the fenced completion never runs).
"""

from __future__ import annotations

import contextlib

import pytest

from tui_gateway import server
from tui_gateway.tool_progress import lifecycle_publish_scope

SID = "fence-sid"
CALL_ID = "call-1"


class AdmitFirst:
    """Guard that admits the first ``limit`` checks, then refuses."""

    def __init__(self, limit: int):
        self.limit = limit
        self.checks = 0

    def __call__(self):
        self.checks += 1
        return contextlib.nullcontext(self.checks <= self.limit)


@pytest.fixture()
def frames(monkeypatch):
    written = []
    monkeypatch.setattr(server, "write_json", lambda frame: written.append(frame) or True)
    return written


@pytest.fixture()
def session(monkeypatch):
    state = {"tool_progress_mode": "all", "edit_snapshots": {}, "tool_started_at": {}}
    monkeypatch.setitem(server._sessions, SID, state)
    monkeypatch.setattr("agent.display.capture_local_edit_snapshot", lambda *a, **k: "snapshot")
    return state


@contextlib.contextmanager
def bound(guard):
    token = lifecycle_publish_scope.set(guard)
    try:
        yield
    finally:
        lifecycle_publish_scope.reset(token)


def tool_start_frames(frames):
    return [f for f in frames if f["params"]["type"] == "tool.start"]


def test_live_publication_writes_start_and_records_state(frames, session):
    with bound(AdmitFirst(10)):
        server._on_tool_start(SID, CALL_ID, "read_file", {"path": "a.txt"})

    assert len(tool_start_frames(frames)) == 1
    assert session["edit_snapshots"] == {CALL_ID: "snapshot"}
    assert CALL_ID in session["tool_started_at"]


def test_stop_between_start_publications_leaves_no_state(frames, session):
    # Two admissions cover the published tool.start; Stop lands right after.
    with bound(AdmitFirst(2)):
        server._on_tool_start(SID, CALL_ID, "read_file", {"path": "a.txt"})

    assert len(tool_start_frames(frames)) == 1
    assert session["edit_snapshots"] == {}
    assert session["tool_started_at"] == {}


def test_emit_writes_nothing_when_publication_is_refused(frames, session):
    with bound(AdmitFirst(0)):
        assert server._emit("tool.progress", SID, {"name": "read_file", "preview": "x"}) is False

    assert frames == []
