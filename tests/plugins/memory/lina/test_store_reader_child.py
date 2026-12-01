"""The persistent reader child's lease and read deadlines and its output streams (lina#944)."""

import os
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

import pytest

from hermes_state_store import MessageStore
from plugins.memory.lina import store_reader
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("posix")


@pytest.fixture
def reader(tmp_path, monkeypatch):
    def install(script: str) -> None:
        binary = tmp_path / "lina-store-reader"
        binary.write_text("#!/bin/sh\n" + script, encoding="utf-8")
        binary.chmod(0o755)

    monkeypatch.setenv("PATH", f"{tmp_path}{os.pathsep}/usr/bin{os.pathsep}/bin")
    yield install
    store_reader.close()


def _read(store):
    return store_reader.search_memory(store, "needle", sources=["agent"], limit=1,
                                      authors=None, speakers=None, session_id="")


def test_time_queued_for_a_busy_store_does_not_shorten_the_read(tmp_path, reader, monkeypatch):
    received, gate = tmp_path / "received", tmp_path / "gate"
    os.mkfifo(gate)
    reader(f"read -r request\n: > '{received}'\nread -r go < '{gate}'\nprintf '[]\\n'\n"
           "while read -r request; do printf '[]\\n'; done\n")
    clock = [1000.0]
    monkeypatch.setattr(store_reader, "time", SimpleNamespace(monotonic=lambda: clock[0]))
    store = MessageStore("synthetic", dsn="synthetic-dsn")
    queued = threading.Event()

    def on_wait(frame, event, arg):
        if event == "call" and frame.f_code is threading.Condition.wait.__code__:
            caller = frame.f_back
            while caller is not None and caller.f_code.co_filename != store_reader.__file__:
                caller = caller.f_back
            if caller is not None:
                queued.set()

    def read_after_queueing():
        sys.setprofile(on_wait)
        try:
            return _read(store)
        finally:
            sys.setprofile(None)

    with ThreadPoolExecutor(2) as executor:
        first = executor.submit(_read, store)
        wait_until(received.exists, timeout=10, what="the first request reached the child")
        second = executor.submit(read_after_queueing)
        assert queued.wait(timeout=10), "the second request did not wait for the store's child"
        clock[0] += 3600
        with gate.open("w") as release:
            release.write("go\n")
        assert first.result(timeout=10) == []
        assert second.result(timeout=10) == []


def test_child_stderr_does_not_reach_the_parent(reader, capfd):
    reader("printf 'reader-stderr-marker\\n' >&2\nwhile read -r request; do printf '[]\\n'; done\n")

    assert _read(MessageStore("synthetic", dsn="synthetic-dsn")) == []

    assert "reader-stderr-marker" not in capfd.readouterr().err
