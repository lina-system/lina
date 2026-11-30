"""A file node: a device the hub reaches over ssh with no LINA on it (``kind: file`` in ``devices.workers``).

The node has bash and coreutils but no git, no service manager and no recent Python, so it cannot run
``lina worker _device``; ``FileNodeTransport`` answers ``hello`` and ``probe`` for it on the hub. Its one runner was
removed (lina#973), so it has none until it gets another: it stays in the device list, reachable and with its disk
and load, but answers not ready and takes no run.
"""

from __future__ import annotations

import json
import shlex
import subprocess
from pathlib import Path

from hermes_cli.worker import file_node_bash as bash
from hermes_cli.worker import settings
from hermes_cli.worker.transport import Reply

NO_RUNNER = "a file node has no runner: it ran omo only, and omo was removed (lina#973)"
VERBS = ("hello", "probe")


def _answer(value: dict) -> Reply:
    return Reply(1 if value.get("action") == "error" else 0, (json.dumps(value, ensure_ascii=False) + "\n").encode())


def _fields(reply: Reply) -> dict[str, str]:
    lines = reply.out.decode("utf-8", "replace").splitlines()
    return dict(line.split("=", 1) for line in lines if "=" in line)


class FileNodeTransport:
    def __init__(self, device: settings.Device, worker_root: Path, connect_timeout: int = 10):
        self.device, self.worker_root, self.connect_timeout = device, worker_root, connect_timeout

    def call(self, verb: list[str], stdin: bytes = b"", timeout: float = 120) -> Reply:
        handler = {"hello": self._hello, "probe": self._probe}.get(verb[0])
        if handler is None:
            return _answer({"action": "error", "reason": NO_RUNNER})
        try:
            return handler(verb[1:], timeout)
        except ValueError as exc:  # a garbled fact line from the node
            return _answer({"action": "error", "reason": f"{verb[0]}: {exc}"[:300]})

    def rsh(self, script: str, timeout: float = 120) -> Reply:
        """*script* under bash on the node (its login shell is not bash)."""
        remote = shlex.join(["bash", "-c", script, "lina-file-node"])
        argv = ["ssh", "-o", "BatchMode=yes", "-o", f"ConnectTimeout={self.connect_timeout}", self.device.host, remote]
        try:
            done = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout, check=False)
        except subprocess.TimeoutExpired:
            return Reply(124, b"", f"{self.device.name}: no answer in {timeout:.0f}s")
        except OSError as exc:
            return Reply(255, b"", str(exc))
        return Reply(done.returncode, done.stdout, done.stderr.decode("utf-8", "replace"))

    def facts(self, timeout: float = 60) -> tuple[Reply, dict]:
        """The node's bash version, free disk, cores and load, asked over ssh so its reachability stays truthful."""
        reply = self.rsh(bash.FACTS, timeout=timeout)
        return reply, _fields(reply)

    def _hello(self, args, timeout) -> Reply:
        from hermes_cli.lina_version import LINA_VERSION
        from hermes_cli.worker.protocol import PROTOCOL_MAX, PROTOCOL_MIN
        reply, found = self.facts(timeout)
        if reply.code != 0:
            return reply
        return _answer({"protocol": {"min": PROTOCOL_MIN, "max": PROTOCOL_MAX}, "instance_id": f"file-node:{self.device.name}",
                        "serve": True, "version": LINA_VERSION, "kind": settings.FILE_KIND, "role": self.device.role,
                        "bash": found.get("bash"), "ready": False, "why": NO_RUNNER,
                        "capabilities": {"runners": [], "access_modes": [], "verbs": list(VERBS)}})

    def _probe(self, args, timeout) -> Reply:
        from hermes_cli.worker import runners
        reply, found = self.facts(timeout)
        if reply.code != 0:
            return reply
        name = (args[1] if len(args) > 1 else "") or runners.default_name(settings.section(self.worker_root.parent))
        free_kb = found.get("free_kb", "")
        return _answer({"runner": name, "ready": False, "why": NO_RUNNER, "serve": True, "running": 0,
                        "bid_running": 0, "named_running": 0, "memory_max": None,
                        "cores": int(found.get("cores") or 1), "load": float(found.get("load") or 0),
                        "free_gb": int(free_kb) >> 20 if free_kb.isdigit() else 0, "repo": True,
                        "kind": settings.FILE_KIND})
