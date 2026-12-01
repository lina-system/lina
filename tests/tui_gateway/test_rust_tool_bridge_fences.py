"""Fences of a bridged tool round: when callbacks may run and when a call may be dispatched."""

from __future__ import annotations

import threading
from types import SimpleNamespace

import pytest

from tui_gateway.contracts.compute_host import AssistantHead, ToolCall
from tui_gateway.rust_tool_bridge import RustToolRound
from tui_gateway.tool_progress import _tool_publication


class Proc:
    def __init__(self):
        self.code = None

    def poll(self):
        return self.code


class Recorder:
    """Stands in for an agent callback; remembers every invocation and what publication admitted."""

    def __init__(self):
        self.entered = []

    def __call__(self, *args, **kwargs):
        with _tool_publication() as live:
            self.entered.append((args, kwargs, live))


def make_call(call_id="call-1"):
    return ToolCall.model_validate({
        "v": 1, "sid": "sid-1", "turn_id": "turn-1", "round_no": 1, "index": 0, "call_id": call_id,
        "name": "read_file", "type": "tool.call", "count": 1, "arguments": "{}",
        "assistant": AssistantHead(content=None, finish_reason="tool_calls").model_dump(),
    })


def make_round():
    # Only the state the fences read; the full constructor needs a live session and lease.
    proc = Proc()
    frames = []
    agent = SimpleNamespace(tool_start_callback=Recorder(), tool_complete_callback=Recorder(),
                            tool_progress_callback=Recorder())
    host = SimpleNamespace(_proc=proc, _lock=threading.RLock(), sid="sid-1", _send_frame=frames.append)
    rnd = RustToolRound.__new__(RustToolRound)
    rnd.host, rnd.proc, rnd.session, rnd.agent = host, proc, {}, agent
    rnd.lock = threading.Condition(threading.RLock())
    rnd.stopped, rnd.executing, rnd._workers, rnd._states = False, False, 0, {}
    return rnd, frames


def break_round(rnd, how):
    if how == "stopped":
        rnd.stopped = True
    elif how == "child-exited":
        rnd.proc.code = 1
    else:
        # A restarted host owns a new pipe; this round's child is not the live one.
        rnd.host._proc = Proc()


def callbacks(rnd):
    return [rnd.agent.tool_start_callback, rnd.agent.tool_complete_callback, rnd.agent.tool_progress_callback]


def test_live_round_runs_callbacks_and_relays_progress():
    rnd, frames = make_round()
    start, complete, progress = callbacks(rnd)
    with rnd._relay_progress([make_call()]):
        rnd.agent.tool_start_callback("call-1", "read_file", {})
        rnd.agent.tool_progress_callback("tool.progress", tool_call_id="call-1", progress=0.25)
        rnd.agent.tool_progress_callback("tool.progress", tool_call_id="call-1", progress=0.5)
        rnd.agent.tool_complete_callback("call-1", "read_file", {}, "ok")
    assert [e[2] for e in start.entered + complete.entered] == [True, True]
    assert len(progress.entered) == 2
    assert [(f["type"], f["call_id"], f["seq"], f["progress"]) for f in frames] == [
        ("tool.progress", "call-1", 1, 0.25), ("tool.progress", "call-1", 2, 0.5)]


@pytest.mark.parametrize("how", ["stopped", "child-exited", "host-restarted"])
def test_dead_round_enters_no_callback_and_sends_no_frame(how):
    rnd, frames = make_round()
    recorders = callbacks(rnd)
    with rnd._relay_progress([make_call()]):
        break_round(rnd, how)
        rnd.agent.tool_start_callback("call-1", "read_file", {})
        rnd.agent.tool_progress_callback("tool.progress", tool_call_id="call-1", progress=0.5)
        rnd.agent.tool_complete_callback("call-1", "read_file", {}, "ok")
    # Callbacks read snapshots and can block, so a dead round must not even enter them.
    assert [r.entered for r in recorders] == [[], [], []]
    assert frames == []


@pytest.mark.parametrize("how", ["child-exited", "host-restarted"])
def test_publication_is_refused_when_round_dies_inside_callback(how):
    rnd, _ = make_round()
    seen = []

    def start(*args):
        break_round(rnd, how)
        with _tool_publication() as live:
            seen.append(live)

    rnd.agent.tool_start_callback = start
    with rnd._relay_progress([make_call()]):
        rnd.agent.tool_start_callback("call-1", "read_file", {})
    assert seen == [False]


def test_publication_scope_ends_with_the_callback():
    rnd, _ = make_round()
    with rnd._relay_progress([make_call()]):
        rnd.agent.tool_start_callback("call-1", "read_file", {})
    # Same thread, later: the round's fence must not outlive its callback and refuse ordinary writes.
    with _tool_publication() as live:
        assert live is True


def test_relay_restores_the_original_callbacks():
    rnd, _ = make_round()
    originals = callbacks(rnd)
    with rnd._relay_progress([make_call()]):
        assert callbacks(rnd) != originals
    assert callbacks(rnd) == originals


def reserve(rnd, **session):
    rnd.session.update(session)
    rnd._states["r", "c"] = "reserved"


def test_dispatch_admits_a_reserved_call_once():
    rnd, _ = make_round()
    reserve(rnd)
    with rnd.dispatch("r", "c") as admitted:
        assert admitted is True
        assert rnd._states["r", "c"] == "running"
        assert rnd._workers == 1
    assert rnd._workers == 0
    with rnd.dispatch("r", "c") as again:
        assert again is False


@pytest.mark.parametrize("session", [{"_turn_cancel_requested": True}, {"_closing": True}],
                         ids=["cancel-requested", "closing"])
def test_dispatch_refuses_when_the_turn_is_ending(session):
    rnd, _ = make_round()
    reserve(rnd, **session)
    with rnd.dispatch("r", "c") as admitted:
        assert admitted is False
    assert rnd._states["r", "c"] == "reserved"
    assert rnd._workers == 0
