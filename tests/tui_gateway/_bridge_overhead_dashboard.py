"""Benchmark-only setup of the real dashboard and its isolated compute hosts."""

from __future__ import annotations

import json
import os
import sys
from collections import Counter
from pathlib import Path
from threading import Lock
from time import monotonic_ns

from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway._turn_host_fixture_clock import install


def install_surface() -> None:
    install()
    dashboard.install_surface()
    from tools.registry import registry

    dispatch = registry.dispatch

    def timed_dispatch(*args, **kwargs):
        started = monotonic_ns()
        try:
            return dispatch(*args, **kwargs)
        finally:
            dashboard._record("execution", elapsed_ns=monotonic_ns() - started)

    registry.dispatch = timed_dispatch


def _install_pipe_meter():
    from tui_gateway.host_supervisor import HostSupervisor
    from tui_gateway.rust_host_supervisor import RustHostSupervisor

    spawn = HostSupervisor._spawn_locked
    validate = HostSupervisor._validate_hello
    lock = Lock()
    counts = Counter()
    sizes = Counter()
    active = False

    def spawn_host(host, *, reason):
        host._benchmark_spawn_ns = monotonic_ns()
        return spawn(host, reason=reason)

    def count(direction, frame, size):
        nonlocal active
        kind = frame["type"]
        with lock:
            if direction == "out" and kind == "turn.start":
                counts.clear()
                sizes.clear()
                active = True
            if active:
                event = frame["message"].get("params", {}) if kind == "rpc" else {}
                subtype = event.get("type")
                key = f"{direction}.{kind}" + (f".{subtype}" if subtype else "")
                counts[key] += 1
                sizes[key] += size
                if direction == "in" and kind in {"turn.end", "turn.error"}:
                    dashboard._record("pipe", frames=dict(counts), bytes=dict(sizes))
                    active = False

    class MeteredInput:
        def __init__(self, stream):
            self.stream = stream

        def write(self, line):
            # Count the production serializer's actual UTF-8 line, including its LF.
            # The pipe's writer lock also orders the start against the first reply.
            count("out", json.loads(line), len(line.encode("utf-8")))
            return self.stream.write(line)

        def __getattr__(self, name):
            return getattr(self.stream, name)

    def hello(host):
        validate(host)
        dashboard._record("hello", elapsed_ns=monotonic_ns() - host._benchmark_spawn_ns)
        host._proc.stdin = MeteredInput(host._proc.stdin)

    def observe_lines(lines, stripped_lf):
        def measured(host, proc):
            for line in lines(host, proc):
                count("in", json.loads(line), len(line.encode("utf-8")) + stripped_lf)
                yield line
        return measured

    for cls in (HostSupervisor, RustHostSupervisor):
        cls._stdout_lines = observe_lines(cls._stdout_lines, int(cls is RustHostSupervisor))
    HostSupervisor._spawn_locked = spawn_host
    HostSupervisor._validate_hello = hello


def _serve():
    from tests.tui_gateway._turn_host_parity_support import MODEL_KEY
    from tui_gateway import server
    from tui_gateway.rust_host_supervisor import RustHostSupervisor

    read_config = server._load_dashboard_process_isolation_config
    impl = os.environ["BENCHMARK_HOST"]

    def selected_config(cfg=None):
        return {**read_config(cfg), "compute_host_impl": impl}

    def prepare(sid, delay=0.05):
        # Host temperature is the only prewarm. Both arms start with an empty draft.
        if os.environ["BENCHMARK_TEMPERATURE"] == "warm":
            cfg = selected_config()
            session = server._sessions[sid]
            if impl == "rust":
                host = RustHostSupervisor(
                    sid, session, home=str(Path.home()), endpoint=os.environ["BENCHMARK_ENDPOINT"],
                    credentials={"OPENAI_API_KEY": MODEL_KEY}, cfg=cfg,
                )
                session["_rust_host"] = host
            else:
                host = server._get_compute_host_supervisor(cfg)
            host.start()

    server._schedule_agent_build = prepare
    server._load_dashboard_process_isolation_config = selected_config
    _install_pipe_meter()
    dashboard._serve()


if __name__ == "__main__" and len(sys.argv) == 2:
    _serve()
