"""Stop must not hold the supervisor lock while it writes to a stalled sink (lina#1194)."""

from __future__ import annotations

import contextlib
import json
import os
import select
import subprocess
import sys
import threading
from threading import Condition, Event, Lock, RLock
from types import SimpleNamespace

import pytest

from tests.waiting import wait_until
from tui_gateway import server_requests
from tui_gateway.host_supervisor import HostSupervisor
from tui_gateway.rust_host_supervisor import RustHostSupervisor
from tui_gateway.rust_tool_bridge import RustToolRound

pytestmark = pytest.mark.platforms("linux")

BOUND = 5.0
SID = "sid"
TURN = "turn-1"


@pytest.fixture
def host(tmp_path, monkeypatch):
    cfg = {"compute_host_heartbeat_secs": 15, "compute_host_respawn_max": 1}
    session = {"session_key": "stored", "history_lock": Lock(), "running": True,
               "history": [], "profile_home": str(tmp_path)}
    monkeypatch.setattr(HostSupervisor, "start", lambda _self: None)
    host = RustHostSupervisor(SID, session, home=str(tmp_path),
                              credentials={"OPENAI_API_KEY": "synthetic-key"},
                              endpoint="http://127.0.0.1:1", cfg=cfg)
    host._pending_turns[TURN] = (SID, None)
    server_requests.reset_for_tests()
    yield host
    server_requests.reset_for_tests()


@pytest.fixture
def child():
    code = "import threading; threading.Event().wait()"
    proc = subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.PIPE, text=True, bufsize=1)
    yield proc
    proc.kill()
    proc.wait()
    with contextlib.suppress(OSError):
        proc.stdin.close()


def _stop_in_thread(host) -> threading.Thread:
    thread = threading.Thread(target=host.interrupt, args=(SID,), kwargs={"turn_id": TURN}, daemon=True)
    thread.start()
    return thread


def _assert_stop_returns_and_lock_is_free(host, thread) -> None:
    thread.join(BOUND)
    assert not thread.is_alive(), "interrupt did not return"
    assert host._lock.acquire(timeout=BOUND), "supervisor lock is held"
    host._lock.release()


def _stub_round(host) -> RustToolRound:
    round_ = RustToolRound.__new__(RustToolRound)
    round_.__dict__.update(host=host, lock=Condition(RLock()), stopped=False, stage={}, _states={},
                           agent=SimpleNamespace(hard_interrupt=lambda message=None: None))
    return round_


def _fill_pipe(proc) -> None:
    fd = proc.stdin.fileno()
    os.set_blocking(fd, False)
    try:
        for size in (4096, 1):
            while True:
                try:
                    os.write(fd, b"x" * size)
                except BlockingIOError:
                    break
    finally:
        os.set_blocking(fd, True)


def test_stalled_client_transport_does_not_hold_the_supervisor_lock(host, child, monkeypatch):
    stalled, release, emitted = Event(), Event(), []

    def emit(name, _sid, payload):
        stalled.set()
        release.wait()
        emitted.append((name, payload["method"]))

    monkeypatch.setattr(server_requests, "_emit", emit)
    server_requests.send_async("approval", SID, {"request_id": "req-1", "command": "ls"}, lambda _result: None)
    host._proc, host._tool_round = child, _stub_round(host)

    thread = _stop_in_thread(host)
    try:
        assert stalled.wait(BOUND), "request.cancel was never attempted"
        _assert_stop_returns_and_lock_is_free(host, thread)
    finally:
        release.set()
    wait_until(lambda: emitted, what="request.cancel emitted after the stall")
    assert emitted == [("request.cancel", "approval")]


def test_delayed_cancel_spares_the_next_turns_approval(host, child, monkeypatch):
    go, done = Event(), Event()
    cancel = server_requests.cancel

    def delayed_cancel(*args, **kwargs):
        go.wait()
        cancel(*args, **kwargs)
        done.set()

    monkeypatch.setattr(server_requests, "cancel", delayed_cancel)
    server_requests.send_async("approval", SID, {"request_id": "old", "command": "ls"}, lambda _result: None)
    host._proc, host._tool_round = child, _stub_round(host)

    host.interrupt(SID, turn_id=TURN)
    server_requests.send_async("approval", SID, {"request_id": "next", "command": "ls"}, lambda _result: None)
    go.set()
    assert done.wait(BOUND), "deferred cancel never ran"
    assert [r["params"]["request_id"] for r in server_requests.open_requests(SID)] == ["next"]


def test_full_child_stdin_pipe_does_not_hold_the_supervisor_lock(host, tmp_path):
    gate = tmp_path / "drain"
    code = ("import os, sys, time\n"
            f"while not os.path.exists({str(gate)!r}): time.sleep(0.01)\n"
            "for line in sys.stdin:\n"
            "    if '\"type\":\"interrupt\"' in line: print(line[line.index('{'):], end='', flush=True); break\n")
    proc = subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            text=True, bufsize=1)
    try:
        _fill_pipe(proc)
        host._proc = proc

        thread = _stop_in_thread(host)
        try:
            _assert_stop_returns_and_lock_is_free(host, thread)
        finally:
            gate.touch()
        assert select.select([proc.stdout], [], [], BOUND)[0], "interrupt frame never reached the child"
        frame = json.loads(proc.stdout.readline())
        assert (frame["type"], frame["turn_id"], frame["reason"]) == ("interrupt", TURN, "interrupt")
    finally:
        proc.kill()
        proc.wait()
