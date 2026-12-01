"""Supervisor for the dashboard compute-host child: with ``dashboard.turn_isolation``
agent turns run in one persistent ``python -m tui_gateway.compute_host`` child so heavy
agent threads do not contend with the serving process' event loop for the GIL."""

from __future__ import annotations

import contextlib
import errno
import json
import logging
import os
import queue
import re
import signal
import subprocess
import sys
import threading
import time
import traceback
import uuid
from collections.abc import Callable
from pathlib import Path
from typing import Any

from hermes_constants import get_hermes_home
from tools.environments.local import hermes_subprocess_env

logger = logging.getLogger(__name__)

MUTATOR_ROUTE_TABLE: dict[str, str] = {
    "prompt.submit": "turn-path", "session.interrupt": "turn-path", "reload.mcp": "run-concurrent",
    "session.save": "run-concurrent", "session.compress": "idle-gated",
    "prompt.submit.truncate": "idle-gated", "slash.model": "idle-gated",
    "slash.personality": "idle-gated", "slash.prompt": "idle-gated", "slash.compress": "idle-gated",
    "slash.refine": "idle-gated",
    "session.reset": "idle-gated", "session.history.reload": "idle-gated",
    "slash.retry": "idle-gated"}

_REGISTRY_NAME = "dashboard-compute-host.json"
_RESPAWN_WINDOW_SECS = 300.0
_SHUTDOWN_TIMEOUT_SECS = 10.0
# A cold host imports the agent stack before its hello (~1.3s idle, 5s+ on a loaded box).
_HELLO_TIMEOUT_SECS = 10.0
# Late control-ack handlers: a compress that outlives its RPC waiter can run for the full
# compression ceiling plus a stall-fallback retry, so keep registrations past that — bounded.
# See #97948.
_LATE_CONTROL_TTL_SECS = 1800.0
_LATE_CONTROL_MAX = 64
# Host frames whose ``request_id`` resolves a pending/late control waiter.
_CONTROL_REPLY_TYPES = frozenset({
    "control.ack", "control.error", "respond.ack", "respond.error", "interrupt.ack",
    "reload_mcp.ack", "shutdown.ack"})
_TURN_TERMINAL_TYPES = frozenset({"turn.end", "turn.error"})
_TURN_REQUEST_TYPES = frozenset({"context.preflight", "iteration.summary", "model.retry", "read_file.policy"})
_TURN_FRAME_FAILURE = "Could not process a compute host turn frame"
# Give the child time to settle an interrupted turn, including a native read
# that was authorized before interrupt and is still awaiting the parent.
_FRAME_INTERRUPT_GRACE_SECS = 6.0
# A shared Python host writes history for every session. Give a slow cooperative
# interrupt longer before the whole child is retired.
_SHARED_FRAME_SETTLE_SECS = 30.0


def append_log_record(path: str | Path, record: str) -> None:
    """Append one log record using O_APPEND and exactly one os.write call."""
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    text = record if record.endswith("\n") else f"{record}\n"
    if os.name == "nt":
        # CRT O_APPEND is seek+write, not an atomic append across handles.
        # FILE_APPEND_DATA without FILE_WRITE_DATA makes the kernel append.
        import win32con
        import win32file
        from ntsecuritycon import FILE_APPEND_DATA
        handle = win32file.CreateFile(
            str(path), FILE_APPEND_DATA,
            win32con.FILE_SHARE_READ | win32con.FILE_SHARE_WRITE | win32con.FILE_SHARE_DELETE,
            None, win32con.OPEN_ALWAYS, win32con.FILE_ATTRIBUTE_NORMAL, None,
        )
        try:
            win32file.WriteFile(handle, text.encode("utf-8", errors="replace"))
        finally:
            handle.Close()
        return
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    try:
        os.write(fd, text.encode("utf-8", errors="replace"))
    finally:
        os.close(fd)


def _repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def _known_build_sha(value: Any) -> bool:
    return isinstance(value, str) and value != "0" * 40 and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def _build_sha() -> str:
    """Resolve the running code's install stamp or checkout revision."""
    from hermes_cli.version_info import get_version_info

    try:
        info = get_version_info()
    except (TypeError, ValueError):
        return "unknown"  # Malformed install metadata cannot identify this build.
    # The version display can use a checkout under the process home as a fallback.
    if info.source == "git" and not (_repo_root() / ".git").exists():
        return "unknown"
    return info.commit if info.commit is not None and _known_build_sha(info.commit) else "unknown"


class NativeHostBuildError(RuntimeError):
    """The Python parent and Rust executable could not prove matching revisions."""


class HostExitingError(BlockingIOError):
    """The previous child has exited and the exit watcher has not cleared it yet."""

    def __init__(self) -> None:
        super().__init__(errno.EAGAIN, "compute host is restarting, try again")

    def __str__(self) -> str:
        return self.strerror


def _exception_summary(exc: BaseException) -> str:
    # Source lines, locals and exception messages can all contain frame values.
    locations = " -> ".join(
        f"{frame.f_code.co_filename}:{lineno} in {frame.f_code.co_name}"
        for frame, lineno in traceback.walk_tb(exc.__traceback__)
    )
    return f"{type(exc).__name__} at {locations}"


def _log_frame_failure(failure: str, exc: Exception) -> None:
    summaries = []
    cause: BaseException | None = exc
    while cause is not None and len(summaries) < 8:
        summaries.append(_exception_summary(cause))
        cause = cause.__cause__ or (None if cause.__suppress_context__ else cause.__context__)
    logger.error("%s: %s", failure, "; caused by ".join(summaries))


def _call_logged(cb: Callable[[dict], None], frame: dict, failure: str) -> None:
    """Invoke a host-frame callback; a raising callback is logged, never propagated."""
    try:
        cb(frame)
    except Exception as exc:  # health: allow BLE001 -- isolate arbitrary parent callbacks at the frame boundary
        _log_frame_failure(failure, exc)


def _pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except Exception as exc:
        return isinstance(exc, PermissionError)


def _signal_pid(pid: int, sig: int, label: str) -> bool:
    """Send ``sig``; False when the pid is gone or the signal failed (logged)."""
    try:
        os.kill(pid, sig)
        return True
    except ProcessLookupError:
        return False
    except Exception:
        logger.debug("failed to %s compute host pid=%s", label, pid, exc_info=True)
        return False


def is_compute_host_identity(pid: int) -> bool:
    import psutil

    if pid <= 0:
        return False
    try:
        process = psutil.Process(pid)
        executable = Path(process.exe()).name
        if os.name == "nt":
            executable = executable.casefold().removesuffix(".exe")
        if executable == "lina-turn-host":
            return True
        return executable.startswith("python") and process.cmdline()[1:3] == ["-m", "tui_gateway.compute_host"]
    except (psutil.Error, OSError):
        return False


class HostSupervisor:
    """Own one persistent compute-host child and relay its frames."""

    requires_build_sha = False
    # The exit watcher clears an exited child within milliseconds of its exit.
    exit_retry_secs = 1.0
    # A per-session supervisor binds this before spawning its dedicated child.
    sid: str | None = None

    def __init__(
        self, *, registry_path: str | Path | None = None, argv: list[str] | None = None,
        cwd: str | Path | None = None, env: dict[str, str] | None = None,
        rpc_sink: Callable[[dict], None] | None = None, respawn_max: int = 3,
        heartbeat_secs: int = 15, expected_build_sha: str | None = None,
        expected_hermes_home: str | None = None, autostart: bool = True) -> None:
        self.registry_path = (
            Path(registry_path) if registry_path is not None
            else get_hermes_home() / "state" / _REGISTRY_NAME)
        self.argv = argv or [sys.executable, "-m", "tui_gateway.compute_host"]
        self.cwd = Path(cwd) if cwd is not None else _repo_root()
        self.env = env
        self.rpc_sink = rpc_sink or (lambda _obj: None)
        self.respawn_max = max(0, int(respawn_max))
        self.heartbeat_secs = max(1, int(heartbeat_secs))
        self.expected_build_sha = _build_sha() if expected_build_sha is None else expected_build_sha
        self.expected_hermes_home = (
            str(get_hermes_home()) if expected_hermes_home is None else expected_hermes_home)
        self._lock = threading.RLock()
        self._stdin_lock = threading.Lock()
        self._proc: subprocess.Popen[str] | None = None
        self._hello_event = threading.Event()
        self._hello: dict[str, Any] = {}
        self._closing = False
        self._retiring_for_frame_failure = False
        self._stopped_respawning = False
        self._restart_times: list[float] = []
        self._pending_turns: dict[str, tuple[str, Callable[[dict], None] | None]] = {}
        self._pending_controls: dict[str, queue.Queue[dict]] = {}
        # request_id -> (registered_at, handler) for control waiters that timed out while their
        # host work still runs, so the eventual control.ack is not silently dropped.
        # The host emits its control.ack whenever it finishes; without this the ack matched no queue and was
        # silently dropped. See #97948.
        self._late_control_handlers: dict[str, tuple[float, Callable[[dict], None]]] = {}
        self._stderr_tail: list[str] = []
        self._last_progress_counter = 0
        if autostart:
            self.start()

    @property
    def pid(self) -> int:
        proc = self._proc
        return int(proc.pid or 0) if proc is not None else 0

    def is_running(self) -> bool:
        proc = self._proc
        return (proc is not None and proc.poll() is None
                and not self._retiring_for_frame_failure and not self._stopped_respawning)

    def start(self) -> None:
        deadline = time.monotonic() + self.exit_retry_secs
        delay = 0.05
        while True:
            try:
                with self._lock:
                    return self._start_locked()
            except HostExitingError:
                if time.monotonic() + delay > deadline:
                    raise
            time.sleep(delay)
            delay *= 2

    def _start_locked(self) -> None:
        if self.is_running():
            return
        if self._proc is not None and not self._closing:
            raise HostExitingError()
        self._closing = False
        self.reconcile_startup_orphan()
        self._spawn_locked(reason="startup")

    def shutdown(self) -> None:
        with self._lock:
            self._closing = True
            proc = self._proc
        if proc is None:
            return
        try:
            if proc.poll() is None and proc.stdin is not None:
                self._send_frame({"type": "shutdown", "request_id": f"shutdown-{uuid.uuid4().hex}"})
                proc.wait(timeout=_SHUTDOWN_TIMEOUT_SECS)
        except Exception:
            self._terminate_process(proc)
        finally:
            self._remove_registry()

    def reconcile_startup_orphan(self) -> str:
        """Terminate a stale registered host, guarding against PID reuse."""
        try:
            data = json.loads(self.registry_path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return "none"
        except Exception:
            data = None
        try:
            pid = int((data or {}).get("host_pid") or 0)
        except Exception:
            pid = 0
        if data is None:
            outcome = "invalid-registry"
        elif pid <= 0 or not _pid_alive(pid):
            outcome = "not-running"
        elif not self._pid_matches_compute_host(pid):
            outcome = "pid-reuse-ignored"  # PID reused by another process: never signal it
        else:
            self._terminate_pid(pid, timeout=_SHUTDOWN_TIMEOUT_SECS)
            outcome = "terminated"
        self._remove_registry()
        return outcome

    def submit_turn(self, frame: dict[str, Any], *, on_complete: Callable[[dict], None] | None = None) -> str:
        self.start()
        return self._submit_started_turn(frame, on_complete=on_complete)

    def _submit_started_turn(self, frame: dict[str, Any], *, on_complete: Callable[[dict], None] | None) -> str:
        request_id = str(frame.get("request_id") or uuid.uuid4().hex)
        sid = str(frame.get("sid") or "")
        payload = {**frame, "type": "turn.start", "request_id": request_id}
        with self._lock:
            self._pending_turns[request_id] = (sid, on_complete)
        try:
            self._send_frame(payload)
        except Exception as exc:
            with self._lock:
                self._pending_turns.pop(request_id, None)
            if on_complete is not None:
                on_complete({"type": "turn.error", "sid": sid, "request_id": request_id,
                             "reason": "send_failed", "message": str(exc)})
            raise
        return request_id

    def interrupt(self, sid: str, *, request_id: str | None = None) -> None:
        self.start()
        self._send_frame(
            {"type": "interrupt", "sid": sid, "request_id": request_id or uuid.uuid4().hex})

    def has_pending_turn(self, sid: str) -> bool:
        """True when a host completion callback is still registered for ``sid``.

        Read by the serving process to tell "the host still owes this session a
        terminal frame" from "nothing will ever call back for it". Entries are
        added in :meth:`submit_turn` and removed by ``turn.end``/``turn.error``
        handling or :meth:`_fail_pending_turns`, all under ``self._lock``.
        """
        with self._lock:
            return any(s == sid for s, _cb in self._pending_turns.values())

    def _await_reply(self, frame: dict[str, Any], request_id: str, timeout: float) -> dict:
        """Send ``frame`` and block for the host reply carrying ``request_id``."""
        q: queue.Queue[dict] = queue.Queue(maxsize=1)
        with self._lock:
            self._pending_controls[request_id] = q
        try:
            self._send_frame(frame)
            return q.get(timeout=timeout)
        finally:
            with self._lock:
                self._pending_controls.pop(request_id, None)

    def respond(self, sid: str, params: dict[str, Any], *, timeout: float = 15.0) -> dict:
        """Deliver an interactive prompt response to the host that owns it."""
        self.start()
        request_id = uuid.uuid4().hex
        frame = {"type": "respond", "sid": sid, "request_id": request_id, "params": dict(params)}
        return self._await_reply(frame, request_id, timeout)

    def reload_mcp(self, sid: str, *, request_id: str | None = None) -> dict:
        payload = {"type": "reload_mcp", "sid": sid, "request_id": request_id or uuid.uuid4().hex}
        return self.control(sid, route_name="reload.mcp", wait=True, payload=payload)

    def control(
        self, sid: str, *, route_name: str, payload: dict[str, Any] | None = None,
        wait: bool = True, timeout: float = 30.0, on_late_ack: Callable[[dict], None] | None = None,
    ) -> dict:
        """Send a control frame; with ``wait`` block up to ``timeout`` for its ack. ``on_late_ack``
        (only with ``wait``) keeps the request adoptable after the waiter gives up: the host's
        eventual ``control.ack``/``control.error``/``error`` fires it once (bounded by
        ``_LATE_CONTROL_TTL_SECS``/``_MAX``) instead of being dropped."""
        if route_name not in MUTATOR_ROUTE_TABLE:
            raise ValueError(f"unclassified host mutator route: {route_name}")
        self.start()
        payload = payload or {}
        request_id = str(payload.get("request_id") or uuid.uuid4().hex)
        frame = {"type": "control", **payload, "sid": sid, "route_name": route_name,
                 "request_id": request_id}
        if not wait:
            self._send_frame(frame)
            return {"status": "sent", "request_id": request_id}
        try:
            return self._await_reply(frame, request_id, timeout)
        except queue.Empty:
            if on_late_ack is not None:
                self._register_late_control_handler(request_id, on_late_ack)
            raise

    def _register_late_control_handler(self, request_id: str, handler: Callable[[dict], None]) -> None:
        now = time.monotonic()
        with self._lock:
            handlers = self._late_control_handlers
            for rid in [r for r, (at, _cb) in handlers.items() if now - at > _LATE_CONTROL_TTL_SECS]:
                handlers.pop(rid, None)
            while len(handlers) >= _LATE_CONTROL_MAX:
                handlers.pop(min(handlers, key=lambda rid: handlers[rid][0]), None)
            handlers[request_id] = (now, handler)

    def _deliver_control_frame(self, request_id: str, frame: dict[str, Any]) -> None:
        with self._lock:
            q = self._pending_controls.get(request_id)
            late = None if q is not None else self._late_control_handlers.pop(request_id, None)
        if q is not None:
            with contextlib.suppress(queue.Full):
                q.put_nowait(frame)
        elif late is not None:
            _call_logged(late[1], frame, "compute host late control ack handler failed")

    def _child_environment(self) -> dict[str, str]:
        env = {**hermes_subprocess_env(inherit_credentials=True), **os.environ, **(self.env or {})}
        root = str(_repo_root())
        env.setdefault("PYTHONPATH", root)
        if root not in env["PYTHONPATH"].split(os.pathsep):
            env["PYTHONPATH"] = root + os.pathsep + env["PYTHONPATH"]
        return env

    def _spawn_locked(self, *, reason: str) -> None:
        if self._stopped_respawning:
            raise RuntimeError("compute host respawn disabled after crash loop")
        if self.requires_build_sha and not _known_build_sha(self.expected_build_sha):
            raise NativeHostBuildError("compute host parent build SHA is unknown")
        self._hello_event.clear()
        self._hello = {}
        self._retiring_for_frame_failure = False
        env = self._child_environment()
        env["HERMES_COMPUTE_HOST_HEARTBEAT_SECS"] = str(self.heartbeat_secs)
        # Lossy UTF-8 decode: a locale-mismatched byte must not raise inside the drain threads.
        proc = subprocess.Popen(
            self.argv, cwd=str(self.cwd), env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace", bufsize=1,
            # detached-spawn: ok — compute host exits on its own parent-guard (compute_host._parent_guard_loop) and flushes sessions; a supervisor KILL could cut that flush short
            start_new_session=True)
        self._proc = proc
        for target, name in ((self._drain_stdout, "compute-host-stdout"),
                             (self._drain_stderr, "compute-host-stderr"),
                             (self._wait_for_exit, "compute-host-wait")):
            threading.Thread(target=target, args=(proc,), name=name, daemon=True).start()
        try:
            if not self._hello_event.wait(timeout=_HELLO_TIMEOUT_SECS):
                raise RuntimeError(f"compute host did not send hello; {self._hello_timeout_detail(proc)}")
            self._validate_hello()
            self._persist_registry()
        except (RuntimeError, OSError):
            # Detach before reaping so the exit watcher cannot restart a rejected child.
            self._proc = None
            self._terminate_process(proc)
            raise
        logger.info("compute host started pid=%s reason=%s", proc.pid, reason)

    def _hello_timeout_detail(self, proc: subprocess.Popen[str]) -> str:
        return f"stderr={self._stderr_tail[-5:]}"

    def _validate_hello(self) -> None:
        hello = self._hello
        if not hello:
            raise RuntimeError("compute host missing hello")
        got_home = str(hello.get("hermes_home") or "")
        if got_home and got_home != self.expected_hermes_home:
            raise RuntimeError(
                f"compute host HERMES_HOME mismatch: {got_home} != {self.expected_hermes_home}")
        got_sha = hello.get("build_sha")
        expected = self.expected_build_sha
        if self.requires_build_sha:
            if not _known_build_sha(got_sha):
                raise NativeHostBuildError("compute host child build SHA is unknown")
            if got_sha != expected:
                raise NativeHostBuildError(f"compute host build mismatch: {got_sha} != {expected}")
        elif expected != "unknown" and str(got_sha or "") not in {"", "unknown", expected}:
            raise RuntimeError(f"compute host build mismatch: {got_sha} != {expected}")

    def _persist_registry(self) -> None:
        self.registry_path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.registry_path.with_suffix(self.registry_path.suffix + ".tmp")
        payload = {"host_pid": self.pid, "boot_id": self._hello.get("boot_id") or "",
                   "build_sha": self._hello.get("build_sha") or "", "started_at": time.time(),
                   "argv": self.argv}
        tmp.write_text(json.dumps(payload, sort_keys=True), encoding="utf-8")
        tmp.replace(self.registry_path)

    def _remove_registry(self) -> None:
        try:
            self.registry_path.unlink(missing_ok=True)
        except Exception:
            logger.debug("failed to remove compute host registry", exc_info=True)

    def _send_frame(self, frame: dict[str, Any]) -> None:
        with self._lock:
            proc = self._proc
            if (proc is None or proc.poll() is not None or proc.stdin is None
                    or self._retiring_for_frame_failure):
                raise RuntimeError("compute host is not running")
            self._write_frame(proc, frame)

    def _write_frame(self, proc: subprocess.Popen[str], frame: dict[str, Any]) -> None:
        # Callers that must not wait on the supervisor lock while a full pipe
        # blocks the write still serialize with every other writer here.
        line = json.dumps(frame, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._stdin_lock:
            proc.stdin.write(line)
            proc.stdin.flush()

    def _stdout_lines(self, proc: subprocess.Popen[str]):
        assert proc.stdout is not None
        yield from proc.stdout

    def _drain_stdout(self, proc: subprocess.Popen[str]) -> None:
        active: dict[str, str] = {}
        failed: dict[str, threading.Event] = {}
        for raw in self._stdout_lines(proc):
            if self._proc is not proc:
                break
            if self._retiring_for_frame_failure:
                continue
            try:
                frame = json.loads(raw)
            except json.JSONDecodeError:
                logger.warning("compute host emitted invalid JSON")
                continue
            if not isinstance(frame, dict):
                continue
            self._dispatch_stdout_frame(proc, frame, active, failed)

    def _dispatch_stdout_frame(
        self, proc: subprocess.Popen[str], frame: dict, active: dict[str, str],
        failed: dict[str, threading.Event],
    ) -> None:
        kind = frame.get("type")
        if not isinstance(kind, str):
            return
        sid, request_id = frame.get("sid"), frame.get("request_id")
        terminal = kind in _TURN_TERMINAL_TYPES
        if terminal or kind == "turn.started":
            if not isinstance(sid, str) or not isinstance(request_id, str):
                return
            with self._lock:
                pending = self._pending_turns.get(request_id)
                if self._proc is not proc or pending is None or pending[0] != sid:
                    return
            if kind == "turn.started":
                active[sid] = request_id
            elif active.get(sid) == request_id:
                del active[sid]
        else:
            route = self._progress_route(frame, active)
            if route is None:
                return
            sid, request_id = route

        try:
            if request_id not in failed:
                self._handle_host_frame(frame)
                return
            if not terminal:
                return
        except Exception as exc:  # health: allow BLE001 -- one dispatch fault must not stop the pipe reader
            _log_frame_failure("compute host frame handler failed", exc)
            if not terminal:
                if request_id is not None:
                    settled = failed[request_id] = threading.Event()
                    self._interrupt_failed_turn(proc, sid, request_id, settled)
                return

        if (settled := failed.pop(request_id, None)) is not None:
            settled.set()
        # Preserve the Python host's durable history pointer after it finishes
        # writing. The Rust host settles its admitted row through this callback.
        failure = {
            key: frame[key] for key in ("session_key", "history_version", "message_count", "session_info")
            if key in frame
        }
        failure.update(type="turn.error", sid=sid, request_id=request_id,
                       reason="frame_handler_failed", message=_TURN_FRAME_FAILURE)
        self._complete_host_turn(request_id, failure)

    def _progress_route(self, frame: dict, active: dict[str, str]) -> tuple[str, str | None] | None:
        """Return the active turn route, or no route for stale turn traffic."""
        kind = frame["type"]
        sid = frame.get("sid")
        turn_id = frame.get("turn_id")
        if kind == "rpc":
            message = frame.get("message")
            params = message.get("params") if isinstance(message, dict) else None
            if isinstance(params, dict):
                sid = params.get("session_id") or sid
                if message.get("method") == "compute_host.activity":
                    turn_id = params.get("turn_id")
        elif kind not in _TURN_REQUEST_TYPES:
            return "", None
        if not isinstance(sid, str):
            return "", None
        request_id = active.get(sid)
        if turn_id is not None and turn_id != request_id:
            return None
        return sid, request_id

    def _interrupt_failed_turn(
        self, proc: subprocess.Popen[str], sid: str, request_id: str, settled: threading.Event,
    ) -> None:
        from agent.memory_provider import spawn_context_thread

        # Keep the turn pending until the child is done, so a queued prompt cannot
        # start while the failed turn is still running or writing history.
        with self._lock:
            if self._proc is not proc or request_id not in self._pending_turns:
                return
            # Native requests awaiting a parent reply can require process retirement.
            grace = _FRAME_INTERRUPT_GRACE_SECS if self.sid is not None else _SHARED_FRAME_SETTLE_SECS
            try:
                self._send_frame({"type": "interrupt", "sid": sid, "turn_id": request_id,
                                  "request_id": f"interrupt-{request_id}"})
            except (OSError, RuntimeError, ValueError) as exc:
                _log_frame_failure("compute host frame recovery could not send interrupt", exc)
                grace = 0.0
        spawn_context_thread(
            self._retire_if_turn_unsettled, args=(proc, request_id, settled, grace),
            name="compute-host-frame-recovery",
        ).start()

    def _retire_if_turn_unsettled(
        self, proc: subprocess.Popen[str], request_id: str, settled: threading.Event, grace: float,
    ) -> None:
        if settled.wait(grace):
            return
        with self._lock:
            if (settled.is_set() or self._proc is not proc or self._closing
                    or self._retiring_for_frame_failure or request_id not in self._pending_turns):
                return
            self._retiring_for_frame_failure = True
        # The exit watcher settles all remaining turns only after the child can
        # no longer write. In particular, a retry cannot race a retiring writer.
        logger.error("compute host retired after a turn frame handler failure")
        self._terminate_process(proc)

    def _drain_stderr(self, proc: subprocess.Popen[str]) -> None:
        assert proc.stderr is not None
        for raw in proc.stderr:
            if text := raw.rstrip("\n"):
                self._stderr_tail = (self._stderr_tail + [text])[-80:]
                logger.warning("compute host stderr: %s", text)

    def _handle_host_frame(self, frame: dict[str, Any]) -> None:
        ftype = str(frame.get("type") or "")
        request_id = str(frame.get("request_id") or "")
        if ftype in _CONTROL_REPLY_TYPES or (ftype == "error" and request_id):
            self._deliver_control_frame(request_id, frame)
        elif ftype == "hello":
            self._hello = dict(frame)
            self._hello_event.set()
        elif ftype == "hb":
            self._last_progress_counter = int(frame.get("progress_counter") or self._last_progress_counter)
            logger.debug("compute host heartbeat")
        elif ftype == "rpc":
            if isinstance(frame.get("message"), dict):
                self.rpc_sink(frame["message"])
        elif ftype in _TURN_TERMINAL_TYPES:
            self._complete_host_turn(request_id, frame)

    def _complete_host_turn(self, request_id: str, frame: dict) -> None:
        with self._lock:
            if self._retiring_for_frame_failure:
                return
            pending = self._pending_turns.pop(request_id, None)
        if pending is not None and pending[1] is not None:
            _call_logged(pending[1], frame, "compute host turn completion callback failed")

    def _wait_for_exit(self, proc: subprocess.Popen[str]) -> None:
        code = proc.wait()
        if self._fail_pending_turns(reason="crash", message=f"compute host exited with code {code}", exited=proc):
            self._maybe_respawn_after_crash()

    def _fail_pending_turns(
        self, *, reason: str, message: str, exited: subprocess.Popen[str] | None = None,
    ) -> bool:
        with self._lock:
            if exited is not None:
                if self._closing or self._proc is not exited:
                    return False
                self._proc = None
                self._retiring_for_frame_failure = False
                self._remove_registry()
            pending = self._pending_turns
            self._pending_turns = {}
            # A replacement child must have its own table before callbacks run.
            late = self._late_control_handlers
            self._late_control_handlers = {}
        failure = {"reason": reason, "message": message}
        for request_id, (sid, cb) in pending.items():
            _call_logged(
                self.rpc_sink, {"jsonrpc": "2.0", "method": "event",
                                "params": {"type": "error", "session_id": sid, "payload": {"message": message}}},
                "compute host crash event delivery failed")
            if cb is not None:
                frame = {"type": "turn.error", "sid": sid, "request_id": request_id, **failure}
                _call_logged(cb, frame, "compute host error callback failed")
        # A crashed host never emits the late acks timed-out control waiters still expect; fail
        # them too so the client's "still running" notice can't hang.
        for request_id, (_registered_at, handler) in late.items():
            frame = {"type": "control.error", "request_id": request_id, **failure}
            _call_logged(handler, frame, "compute host late control error handler failed")
        return True

    def _maybe_respawn_after_crash(self) -> None:
        now = time.monotonic()
        self._restart_times = [t for t in self._restart_times if now - t <= _RESPAWN_WINDOW_SECS]
        if len(self._restart_times) >= self.respawn_max:
            self._stopped_respawning = True
            logger.error(
                "compute host crash loop: max %s restarts per 5min reached; not respawning",
                self.respawn_max)
            return
        self._restart_times.append(now)
        # Small bounded backoff; tests and first recovery stay quick.
        delay = min(5.0, 0.25 * (2 ** max(0, len(self._restart_times) - 1)))

        def _respawn() -> None:
            time.sleep(delay)
            with self._lock:
                if self._closing or self._stopped_respawning or self._proc is not None:
                    return
                try:
                    self._spawn_locked(reason="crash")
                except Exception:
                    logger.exception("compute host respawn failed")
        threading.Thread(target=_respawn, name="compute-host-respawn", daemon=True).start()

    _pid_matches_compute_host = staticmethod(is_compute_host_identity)

    def _terminate_pid(self, pid: int, *, timeout: float = _SHUTDOWN_TIMEOUT_SECS) -> None:
        if not _signal_pid(pid, signal.SIGTERM, "SIGTERM"):
            return
        deadline = time.monotonic() + timeout
        while _pid_alive(pid):
            if time.monotonic() >= deadline:
                _signal_pid(pid, signal.SIGKILL, "SIGKILL")
                return
            time.sleep(0.05)

    def _terminate_process(self, proc: subprocess.Popen[str]) -> None:
        if proc.poll() is not None:
            return
        with contextlib.suppress(Exception):
            proc.terminate()
            proc.wait(timeout=_SHUTDOWN_TIMEOUT_SECS)
            return
        for step in (proc.kill, lambda: proc.wait(timeout=2)):
            with contextlib.suppress(Exception):
                step()


__all__ = ["MUTATOR_ROUTE_TABLE", "HostSupervisor", "append_log_record", "is_compute_host_identity"]
