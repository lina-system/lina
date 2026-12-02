"""A real ``python -m gateway.run`` process with an in-memory messaging platform loaded as a bundled plugin.

``GatewayProc`` writes ``<root>/bundled-plugins/chaos-fake/`` (``kind: platform``, the child's
``HERMES_BUNDLED_PLUGINS``) whose ``register`` is this
module's, runs the production entry point in a hermetic home, and owns the loopback socket the adapter dials.
Nothing in the gateway is patched; waits are condition-variable polls against a deadline.

Wire to the test process: JSON lines on one loopback TCP connection.

  test -> adapter   {"op": "msg", "text": ..., "chat": ..., "id": ...}
  adapter -> test   {"ev": "ready"} once connected; {"ev": "send", "chat": ..., "text": ...} per outbound send/edit
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Optional

from gateway.config import Platform, PlatformConfig
from gateway.platforms.base import BasePlatformAdapter, SendResult
from gateway.platforms.event import MessageEvent, MessageType

REPO_ROOT = Path(__file__).resolve().parents[3]
PLATFORM_NAME = "chaosfake"
PLUGIN_DIR_NAME = "chaos-fake"
ALLOW_ALL_ENV = "CHAOS_FAKE_ALLOW_ALL_USERS"
PORT_ENV = "CHAOS_GW_PORT"
BOOT_DEADLINE_S = 180.0
SHUTDOWN_DEADLINE_S = 60.0

PLUGIN_MANIFEST = (
    f"name: {PLUGIN_DIR_NAME}\n"
    "label: Chaos Fake\n"
    "kind: platform\n"
    "version: 0.0.1\n"
    "description: in-memory platform for gateway tests\n"
)
PLUGIN_INIT = "from tests.fakes.platforms.loopback_gateway import register  # noqa: F401\n"


class ChaosFakeAdapter(BasePlatformAdapter):
    def __init__(self, config: PlatformConfig):
        super().__init__(config=config, platform=Platform(PLATFORM_NAME))
        self._reader: Optional[asyncio.StreamReader] = None
        self._writer: Optional[asyncio.StreamWriter] = None
        self._task: Optional[asyncio.Task] = None
        self._seq = 0

    def _emit(self, payload: dict[str, Any]) -> None:
        writer = self._writer
        if writer is None or writer.is_closing():
            return
        writer.write((json.dumps(payload) + "\n").encode())

    async def _read_commands(self) -> None:
        assert self._reader is not None
        while True:
            line = await self._reader.readline()
            if not line:
                return
            try:
                cmd = json.loads(line)
            except json.JSONDecodeError:
                continue
            if cmd.get("op") == "msg":
                chat = str(cmd.get("chat") or "chaos-chat")
                msg_id = str(cmd.get("id") or uuid.uuid4().hex)
                source = self.build_source(
                    chat_id=chat, chat_name=chat, chat_type="dm",
                    user_id="chaos-user", user_name="chaos-user", message_id=msg_id)
                await self.handle_message(MessageEvent(
                    text=str(cmd.get("text") or ""), message_type=MessageType.TEXT,
                    source=source, message_id=msg_id))

    async def connect(self, *, is_reconnect: bool = False) -> bool:
        self._reader, self._writer = await asyncio.open_connection("127.0.0.1", int(os.environ[PORT_ENV]))
        self._task = asyncio.create_task(self._read_commands(), name="chaos-inbound")
        self._mark_connected()
        self._emit({"ev": "ready"})
        return True

    async def disconnect(self) -> None:
        self._mark_disconnected()
        if self._task is not None:
            self._task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await self._task
            self._task = None
        if self._writer is not None:
            with contextlib.suppress(Exception):
                await self._writer.drain()
                self._writer.close()
            self._writer = None

    async def send(self, chat_id: str, content: str, reply_to: Optional[str] = None,
                   metadata: Optional[dict[str, Any]] = None) -> SendResult:
        self._seq += 1
        message_id = f"chaos-out-{self._seq}"
        self._emit({"ev": "send", "chat": str(chat_id), "text": content, "id": message_id})
        return SendResult(success=True, message_id=message_id)

    async def edit_message(self, chat_id: str, message_id: str, content: str, **_kw: Any) -> SendResult:
        self._emit({"ev": "send", "chat": str(chat_id), "text": content, "id": message_id, "edit": True})
        return SendResult(success=True, message_id=message_id)

    async def get_chat_info(self, chat_id: str) -> dict[str, Any]:
        return {"name": chat_id, "type": "dm"}


def register(ctx) -> None:
    """Plugin entry point (``GatewayProc`` writes a plugin dir importing this)."""
    ctx.register_platform(
        name=PLATFORM_NAME,
        label="Chaos Fake",
        adapter_factory=ChaosFakeAdapter,
        check_fn=lambda: True,
        validate_config=lambda _cfg: True,
        is_connected=lambda _cfg: True,
        allow_all_env=ALLOW_ALL_ENV,
    )


@dataclass
class Event:
    ev: str
    data: dict[str, Any]


def _hermetic_env(home: Path, hermes_home: Path) -> dict[str, str]:
    """Child env: fake HOME/HERMES_HOME, no real credentials, repo importable."""
    env = {
        k: v for k, v in os.environ.items()
        if not (
            k.endswith(("_API_KEY", "_TOKEN", "_SECRET"))
            or k.startswith(("HERMES_", "OPENROUTER", "ANTHROPIC", "OPENAI", "NOUS_"))
            or k in {"PYTEST_CURRENT_TEST", "NOTIFY_SOCKET", "INVOCATION_ID", "WATCHDOG_USEC", "WATCHDOG_PID",
                     "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"}
        )
    }
    env.update({
        "HOME": str(home),
        "HERMES_HOME": str(hermes_home),
        "PYTHONPATH": str(REPO_ROOT),
        "PYTHONUNBUFFERED": "1",
        "TZ": "UTC",
        "NO_COLOR": "1",
        # HOME is the tmp root, so the live-DB guard (pytest ancestry) would take the tmp state.db for
        # "production"; the documented child opt-out is safe here.
        "HERMES_STATE_DB_GUARD_BYPASS": "1",
    })
    return env


class GatewayProc:
    """Test-side driver. The caller writes ``hermes_home/config.yaml`` (and ``.env``) before ``start``."""

    def __init__(self, root: Path):
        self.root = root
        self.home = root / "home"
        self.hermes_home = self.home / ".hermes"
        self.hermes_home.mkdir(parents=True, exist_ok=True)
        self.bundled_plugins = root / "bundled-plugins"
        plugin_dir = self.bundled_plugins / PLUGIN_DIR_NAME
        plugin_dir.mkdir(parents=True, exist_ok=True)
        (plugin_dir / "plugin.yaml").write_text(PLUGIN_MANIFEST, encoding="utf-8")
        (plugin_dir / "__init__.py").write_text(PLUGIN_INIT, encoding="utf-8")
        self.log_path = root / "gateway.log"
        self.events: list[Event] = []
        self._cond = threading.Condition()
        self._conn: Optional[socket.socket] = None
        self._listener: Optional[socket.socket] = None
        self.proc: Optional[subprocess.Popen] = None
        self._msg_seq = 0

    def start(self) -> None:
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(1.0)
        self._listener = listener
        env = _hermetic_env(self.home, self.hermes_home)
        env.update({
            PORT_ENV: str(listener.getsockname()[1]),
            ALLOW_ALL_ENV: "true",
            "HERMES_BUNDLED_PLUGINS": str(self.bundled_plugins),
            # Host rendezvous (one-gateway-per-user lock + record) must never see the live gateway.
            "HERMES_GATEWAY_LOCK_DIR": str(self.root / "locks"),
            "HERMES_GATEWAY_MAX_STARTS": "0",
        })
        with open(self.log_path, "wb") as log:
            # Same process group as pytest (no start_new_session): when the runner kills a timed-out
            # file's group, the gateway goes with it instead of outliving the run.
            self.proc = subprocess.Popen(
                [sys.executable, "-m", "gateway.run"], cwd=str(self.home), env=env,
                stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + BOOT_DEADLINE_S
        while True:
            try:
                conn, _ = listener.accept()
                break
            except TimeoutError:
                if self.proc.poll() is not None:
                    raise AssertionError(f"gateway exited during boot rc={self.proc.returncode}\n{self.log_tail()}")
                if time.monotonic() >= deadline:
                    raise AssertionError(f"gateway did not connect the fake platform in {BOOT_DEADLINE_S}s\n"
                                         f"{self.log_tail()}")
        conn.settimeout(None)
        self._conn = conn
        threading.Thread(target=self._pump, name="chaos-gw", daemon=True).start()
        self.wait_for(lambda e: e.ev == "ready", BOOT_DEADLINE_S, "adapter ready")

    def _pump(self) -> None:
        assert self._conn is not None
        buf = b""
        while True:
            try:
                chunk = self._conn.recv(65536)
            except OSError:
                chunk = b""
            if not chunk:
                with self._cond:
                    self.events.append(Event("eof", {}))
                    self._cond.notify_all()
                return
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                try:
                    data = json.loads(line)
                except json.JSONDecodeError:
                    continue
                with self._cond:
                    self.events.append(Event(str(data.get("ev")), data))
                    self._cond.notify_all()

    def stop(self) -> None:
        """Real SIGTERM shutdown; escalates to SIGKILL after SHUTDOWN_DEADLINE_S."""
        if self.proc is None:
            return
        try:
            if self.proc.poll() is None:
                self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=SHUTDOWN_DEADLINE_S)
            except subprocess.TimeoutExpired:
                with contextlib.suppress(OSError):
                    self.proc.kill()
                self.proc.wait(timeout=30)
        finally:
            for sock in (self._conn, self._listener):
                if sock is not None:
                    with contextlib.suppress(OSError):
                        sock.close()

    def send_user(self, text: str, chat: str = "chaos-chat") -> str:
        assert self._conn is not None
        self._msg_seq += 1
        msg_id = f"in-{self._msg_seq}"
        self._conn.sendall((json.dumps({"op": "msg", "text": text, "chat": chat, "id": msg_id}) + "\n").encode())
        return msg_id

    def mark(self) -> int:
        with self._cond:
            return len(self.events)

    def wait_for(self, pred: Callable[[Event], bool], timeout: float, what: str,
                 since: int = 0) -> Optional[Event]:
        """First event at index >= ``since`` matching ``pred``; None at the deadline."""
        deadline = time.monotonic() + timeout
        with self._cond:
            idx = since
            while True:
                while idx < len(self.events):
                    ev = self.events[idx]
                    idx += 1
                    if pred(ev):
                        return ev
                left = deadline - time.monotonic()
                if left <= 0:
                    return None
                self._cond.wait(min(left, 0.5))

    def sends_since(self, since: int) -> list[str]:
        with self._cond:
            return [e.data.get("text") or "" for e in self.events[since:] if e.ev == "send"]

    def log_tail(self, n: int = 80) -> str:
        try:
            lines = self.log_path.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError:
            return "<no gateway log>"
        return "\n".join(lines[-n:])
