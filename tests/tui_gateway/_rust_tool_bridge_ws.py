"""Loopback dashboard and process probes for the tool-bridge parity script."""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import threading
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from time import monotonic
from unittest.mock import patch

from tests.tui_gateway._turn_host_parity_support import ROOT, SESSION_KEY, SID, TIMEOUT, UID_STARTUP
from tests.waiting import wait_until

MODULE = "tests.tui_gateway._rust_tool_bridge_ws"
ADMITTED = ("read_file", "search_files")
TOKEN = "synthetic-loopback-dashboard"


def _record(kind, **fields):
    # A single append per receipt. Never put arguments, output, or the model environment here.
    with (Path.home() / "probe.jsonl").open("a", encoding="utf-8") as sink:
        sink.write(json.dumps({"kind": kind, "pid": os.getpid(), **fields}) + "\n")


def install_surface():
    """Configure the same advertised schemas and result budget in both Python processes."""
    import model_tools
    from agent import tool_executor
    from tools.budget_config import BudgetConfig
    from tools.registry import registry
    from toolsets import create_custom_toolset

    create_custom_toolset("parity_bridge", "Synthetic file workspace", list(ADMITTED))
    dispatch = registry.dispatch

    def observe_dispatch(name, args, **kwargs):
        _record("dispatch", name=name)
        return dispatch(name, args, **kwargs)

    registry.dispatch = observe_dispatch
    if extra := os.environ.get("PARITY_EXTRA_SCHEMA"):
        # The excluded capability is advertised, never invoked. No MCP, plugin,
        # display server or external command is needed to negotiate its schema.
        definitions = model_tools.get_tool_definitions

        def advertised(*args, **kwargs):
            return [*definitions(*args, **kwargs), {"type": "function", "function": {
                "name": extra, "description": "Synthetic excluded capability",
                "parameters": {"type": "object", "properties": {}},
            }}]

        model_tools.get_tool_definitions = advertised
    if os.environ.get("PARITY_SPILL"):
        tool_executor._budget_for_agent = lambda agent: BudgetConfig(turn_budget=2500, preview_size=64)


def _serve():
    import uvicorn
    from fastapi import FastAPI, WebSocket
    from run_agent import AIAgent
    from tui_gateway import server
    from tui_gateway.host_supervisor import HostSupervisor
    from tui_gateway.rust_host_supervisor import RustHostSupervisor

    app = FastAPI()

    @app.websocket("/api/ws")
    async def gateway_ws(ws: WebSocket) -> None:
        from tui_gateway.ws import handle_ws
        await handle_ws(ws, operator=True)
    supervisors = set()
    send = HostSupervisor._send_frame
    submit = RustHostSupervisor.submit_turn
    execute = AIAgent._execute_tool_calls
    child_env = RustHostSupervisor._child_environment
    settle = server._on_compute_host_turn_done

    def observe_frame(host, frame):
        supervisors.add(host)
        if frame["type"] == "tool.result" and os.environ.get("PARITY_KILL_AFTER_EFFECT"):
            # The client checks the committed result, then kills this exact native
            # process. The ordinary pipe-failure and settlement paths resume here.
            (Path.home() / "result-ready").touch()
            host._proc.wait(timeout=TIMEOUT)
        send(host, frame)
        if frame["type"] == "turn.start":
            _record("start", rust=isinstance(host, RustHostSupervisor),
                    bridge=(frame.get("turn_plan") or {}).get("tool_bridge"))
        elif frame["type"] == "tool.result":
            from tools.tool_result_storage import extract_persisted_path

            _record("result", call_id=frame["call_id"], spill=bool(extract_persisted_path(frame["content"])))

    def observe_batch(agent, assistant_message, *args, **kwargs):
        ids = [call.id for call in assistant_message.tool_calls]
        _record("batch", ids=ids)
        result = execute(agent, assistant_message, *args, **kwargs)
        _record("batch_complete", ids=ids)
        return result

    def observe_submit(host, frame, *, on_complete=None):
        if not os.environ.get("PARITY_KILL_AFTER_EFFECT"):
            return submit(host, frame, on_complete=on_complete)

        def terminal(result):
            _record("terminal", type=result["type"], same_turn=result["request_id"] == frame["request_id"])
            return on_complete(result)

        return submit(host, frame, on_complete=terminal)

    def held_settlement(*args, **kwargs):
        if os.environ.get("PARITY_HOLD_SETTLEMENT"):
            # The client has its terminal event, but the session stays running
            # through dashboard shutdown, as when settlement is slow.
            threading.Event().wait()
        return settle(*args, **kwargs)

    def guarded_environment(host):
        return {**child_env(host), **{key: os.environ[key] for key in ("LD_PRELOAD", "PARITY_CONNECT_LOG")}}

    class Dashboard(uvicorn.Server):
        async def startup(self, sockets=None):
            await super().startup(sockets=sockets)
            if self.started:
                (Path.home() / "listening").touch()

    dashboard = Dashboard(uvicorn.Config(app, log_config=None, access_log=False, lifespan="off"))

    def stop_on_eof():
        sys.stdin.buffer.read()
        dashboard.should_exit = True

    threading.Thread(target=stop_on_eof, daemon=True).start()
    with (
        socket.socket(fileno=int(sys.argv[1])) as listener,
        patch.object(server, "_new_runtime_ids", return_value=(SID, "desktop")),
        patch.object(server, "_new_session_key", return_value=SESSION_KEY),
        patch.object(HostSupervisor, "_send_frame", observe_frame),
        patch.object(RustHostSupervisor, "submit_turn", observe_submit),
        patch.object(RustHostSupervisor, "_child_environment", guarded_environment),
        patch.object(AIAgent, "_execute_tool_calls", observe_batch),
        patch.object(server, "_on_compute_host_turn_done", held_settlement),
    ):
        try:
            dashboard.run(sockets=[listener])
        finally:
            # Session shutdown interrupts running turns, and an interrupt starts
            # a stopped host again. Stop the hosts last so none outlives us.
            server._shutdown_sessions()
            for supervisor in supervisors:
                supervisor.shutdown()


class Client:
    def __init__(self, connection, pid):
        self.connection = connection
        self.pid = pid
        self.sequence = 0
        self.events = []

    def _until(self, predicate):
        deadline = monotonic() + TIMEOUT
        while (remaining := deadline - monotonic()) > 0:
            frame = json.loads(self.connection.recv(timeout=remaining))
            if frame.get("method") == "event":
                self.events.append(frame["params"])
            if predicate(frame):
                return frame
        raise TimeoutError("WebSocket script did not reach the expected boundary")

    def rpc(self, method, **params):
        self.sequence += 1
        self.connection.send(json.dumps({"jsonrpc": "2.0", "method": method, "id": self.sequence, "params": params}))
        frame = self._until(lambda f: f.get("id") == self.sequence)
        if "error" in frame:
            raise AssertionError(f"{method} failed with RPC code {frame['error']['code']}")
        return frame["result"]

    def finish(self, after=0):
        def complete(event):
            return event.get("session_id") == SID and event["type"] == "message.complete"

        if not any(map(complete, self.events[after:])):
            self._until(lambda f: f.get("method") == "event" and complete(f["params"]))
        return next(event["payload"] for event in self.events[after:] if complete(event))


def _home_processes(home: Path) -> list[str]:
    marker = f"HERMES_HOME={home}".encode()
    found = []
    for proc in Path("/proc").iterdir():
        try:
            if marker in (proc / "environ").read_bytes().split(b"\0"):
                found.append((proc / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace"))
        except OSError:
            continue
    return found


@contextmanager
def dashboard_ws(home: Path, binary: Path, store_dsn: str, env: dict[str, str]) -> Iterator[Client]:
    from websockets.sync.client import connect

    startup = home / "startup"
    startup.mkdir()
    (startup / "uid-counter").write_text("0")
    (startup / "sitecustomize.py").write_text(
        "import logging, sys\nlogging.disable(logging.CRITICAL)\n"
        f"if any(module in sys.orig_argv for module in ({MODULE!r}, 'tui_gateway.compute_host')):\n"
        f"    from {MODULE} import install_surface\n    install_surface()\n" + UID_STARTUP,
        encoding="utf-8",
    )
    child_env = {
        "PATH": os.pathsep.join((str(binary.parent), os.defpath)),
        "HOME": str(home), "HERMES_HOME": str(home), "LINA_HOME": str(home),
        "TMPDIR": str(home), "XDG_CACHE_HOME": str(home / "cache"),
        "PYTHONPATH": os.pathsep.join((str(startup), str(ROOT))), "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": "C.UTF-8", "TZ": os.environ.get("TZ", "UTC"),
        "HERMES_DASHBOARD_SESSION_TOKEN": TOKEN, "HERMES_TUI_TOOLSETS": "parity_bridge",
        "LINA_STORE_DSN": store_dsn, **env,
    }
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
        with subprocess.Popen(
            [sys.executable, "-m", MODULE, str(listener.fileno())], cwd=ROOT, env=child_env,
            pass_fds=(listener.fileno(),), stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        ) as process:
            try:
                def ready():
                    if process.poll() is not None:
                        raise AssertionError(f"Dashboard exited during startup ({process.returncode})")
                    return (home / "listening").is_file()

                wait_until(ready, timeout=TIMEOUT, what="loopback dashboard startup")
                with connect(f"ws://127.0.0.1:{port}/api/ws?token={TOKEN}", open_timeout=TIMEOUT) as connection:
                    yield Client(connection, process.pid)
            finally:
                process.stdin.close()
                try:
                    process.wait(TIMEOUT)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                    raise
            if process.returncode:
                raise AssertionError(f"Dashboard exited with code {process.returncode}")
            # A host left behind keeps writing under this home after the caller moves it.
            if registered := sorted(path.name for path in (home / "state").glob("dashboard-*.json")):
                raise AssertionError(f"Hosts still registered after the dashboard stopped: {registered}")
            if leftover := _home_processes(home):
                raise AssertionError(f"Processes outlived the dashboard: {leftover}")


if __name__ == "__main__":
    _serve()
