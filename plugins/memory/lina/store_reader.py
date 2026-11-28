"""Persistent JSON-lines client for the Rust lexical memory reader."""

from __future__ import annotations

import argparse
import atexit
import io
import json
import logging
import os
import queue
import subprocess
import threading
import time
from collections.abc import Sequence
from contextlib import suppress
from datetime import datetime
from pathlib import Path
from typing import Literal, TypedDict

from agent.memory_provider import spawn_context_thread
from hermes_platform.resolver import LookupContext, locate_command
from hermes_state_store import MemoryRow, MessageStore, StoreUnavailableError, _memory_row

logger = logging.getLogger(__name__)
_BINARY = "lina-store-reader"
_ROOT = Path(__file__).resolve().parents[3]
_TIMEOUT = 12.0


class ReaderError(RuntimeError):
    """A reader failure with a message safe to log or return to the caller."""


class Request(TypedDict):
    agent_id: str
    query: str
    sources: Sequence[str]
    limit: int
    authors: Sequence[str] | None
    speakers: Sequence[str] | None
    disabled_sources: Sequence[str]
    session_id: str | None


class ReaderStatus(TypedDict):
    backend: Literal["rust", "python", "invalid"]
    binary: str | None
    store_configured: bool | None
    ok: bool
    reason: str | None


def backend() -> Literal["rust", "python"]:
    from hermes_cli.config_effective import load_user_config_effective

    memory = load_user_config_effective().get("memory", {})
    if isinstance(memory, dict) and "store_reader" not in memory:
        if resolve_binary() is not None:
            return "rust"
        _client.warn_once(ReaderError("lina-store-reader was not found on PATH, using Python"), category="fallback")
        return "python"
    selected = memory.get("store_reader") if isinstance(memory, dict) else None
    if selected == "rust":
        return "rust"
    if selected == "python":
        return "python"
    raise ReaderError("memory.store_reader must be rust or python")


def resolve_binary() -> str | None:
    """Use the Rust turn host's PATH, with relative entries rooted at its checkout cwd."""
    path = os.pathsep.join(str(_ROOT / entry) for entry in os.get_exec_path())
    found = locate_command(_BINARY, LookupContext(path=path)).command
    return found[0] if found else None


def _exchange(proc: subprocess.Popen[bytes], payload: bytes, reply: queue.Queue[bytes | ReaderError]) -> None:
    """Own the blocking pipe I/O so the caller can enforce a deadline on every OS."""
    try:
        assert proc.stdin is not None and isinstance(proc.stdout, io.FileIO)
        pending = memoryview(payload)
        while pending:
            written = proc.stdin.write(pending)
            if not written:
                raise ReaderError("could not write a request to the Rust store reader")
            pending = pending[written:]
        # Only the worker touches this buffer. Cleanup can close the raw pipe
        # without acquiring a buffered-reader lock held by a pending readline.
        reader = io.BufferedReader(proc.stdout)
        try:
            response = reader.readline()
        finally:
            reader.detach()
        if not response.endswith(b"\n"):
            raise ReaderError("Rust store reader closed stdout before sending a complete response")
        reply.put_nowait(response)
    except ReaderError as exc:
        reply.put_nowait(exc)
    except (OSError, ValueError):
        reply.put_nowait(ReaderError("Rust store reader pipe failed"))


def _decode(payload: bytes) -> list[MemoryRow]:
    try:
        rows = json.loads(payload)
        if not isinstance(rows, list) or any(not isinstance(row, list) or len(row) != 19 for row in rows):
            raise ReaderError("Rust store reader expected an array of 19-column rows")
        decoded = []
        for row in rows:
            if (type(row[0]) is not int or type(row[10]) is not bool
                    or any(not isinstance(row[index], str) for index in (1, 2, 8, 11, 13))
                    or any(value is not None and not isinstance(value, str) for value in row[1:10] + row[11:])):
                raise ReaderError("Rust store reader returned invalid row data")
            row[8] = datetime.fromisoformat(row[8])
            decoded.append(_memory_row(row))
        return decoded
    except (TypeError, ValueError, RecursionError):
        raise ReaderError("Rust store reader returned invalid row data") from None


class _Client:
    """Serialize requests and own the pipes of one child for the active DSN."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._warning_lock = threading.Lock()
        self._warned: set[str] = set()
        self._proc: subprocess.Popen[bytes] | None = None
        self._dsn: str | None = None

    def _discard(self, *, inherited: bool = False) -> None:
        proc, self._proc = self._proc, None
        self._dsn = None
        if proc is None:
            return
        if not inherited:
            with suppress(ProcessLookupError):
                proc.kill()
        for stream in (proc.stdin, proc.stdout):
            if stream is not None:
                stream.close()
        if not inherited:
            with suppress(subprocess.TimeoutExpired):
                proc.wait(timeout=0.25)

    def after_fork(self) -> None:
        # Only close the inherited pipe copies. The parent still owns its process.
        self._discard(inherited=True)
        self._lock = threading.Lock()
        self._warning_lock = threading.Lock()
        self._warned = set()

    def close(self) -> None:
        if self._lock.acquire(timeout=_TIMEOUT + 0.5):
            try:
                self._discard()
            finally:
                self._lock.release()

    def warn_once(self, error: ReaderError, *, category: Literal["fallback", "failure"] = "failure") -> None:
        with self._warning_lock:
            if category in self._warned:
                return
            self._warned.add(category)
        logger.warning("brain_search: %s. Run python -m plugins.memory.lina.store_reader doctor", error)

    def _start(self, dsn: str, binary: str | None) -> subprocess.Popen[bytes]:
        if self._proc is not None and self._dsn == dsn and self._proc.poll() is None:
            return self._proc
        self._discard()
        binary = binary or resolve_binary()
        if binary is None:
            raise ReaderError("lina-store-reader was not found on PATH")
        env = {"PATH": os.environ.get("PATH", os.defpath), "LINA_STORE_DSN": dsn}
        if system_root := os.environ.get("SystemRoot"):
            env["SystemRoot"] = system_root
        try:
            self._proc = subprocess.Popen(
                [binary, "serve"], cwd=_ROOT, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, bufsize=0,
            )
        except (OSError, ValueError):
            raise ReaderError("could not start lina-store-reader serve") from None
        self._dsn = dsn
        return self._proc

    def request(self, request: Request, dsn: str, *, binary: str | None = None) -> list[MemoryRow]:
        deadline = time.monotonic() + _TIMEOUT
        if not self._lock.acquire(timeout=_TIMEOUT):
            raise ReaderError("timed out waiting for the Rust store reader")
        complete = False
        try:
            payload = (json.dumps(request) + "\n").encode("utf-8")
            proc = self._start(dsn, binary)
            reply: queue.Queue[bytes | ReaderError] = queue.Queue(maxsize=1)
            spawn_context_thread(_exchange, name="lina-store-reader", args=(proc, payload, reply)).start()
            try:
                result = reply.get(timeout=max(0.0, deadline - time.monotonic()))
            except queue.Empty:
                raise ReaderError("Rust store reader did not reply before the deadline") from None
            if isinstance(result, ReaderError):
                raise result
            rows = _decode(result)
            complete = True
            return rows
        finally:
            try:
                if not complete:
                    self._discard()
            finally:
                self._lock.release()


_client = _Client()
atexit.register(_client.close)
if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_client.after_fork)


def warn_once(error: ReaderError) -> None:
    _client.warn_once(error)


def close() -> None:
    _client.close()


def _store_dsn(dsn: str | None = None) -> str:
    from hermes_state_store import resolve_dsn

    try:
        return dsn or resolve_dsn()
    except (StoreUnavailableError, OSError, ValueError):
        raise ReaderError("the memory store connection is not configured") from None


def search_memory(
    store: MessageStore, query: str, *, sources: Sequence[str], limit: int,
    authors: Sequence[str] | None, speakers: Sequence[str] | None, session_id: str,
) -> list[MemoryRow]:
    from hermes_cli.external_messages import disabled_sources, enabled

    return _client.request(Request(
        agent_id=store.agent_id, query=query, sources=sources, limit=limit, authors=authors, speakers=speakers,
        disabled_sources=disabled_sources() if enabled() else ("mail", "slack"), session_id=session_id,
    ), _store_dsn(store._dsn))


def status() -> ReaderStatus:
    """Check the configured backend and probe the Rust binary even when Python is selected."""
    from hermes_constants import get_hermes_home
    from hermes_state_store import agent_id_for

    binary = resolve_binary()
    result = ReaderStatus(backend="invalid", binary=binary, store_configured=None, ok=False, reason=None)
    try:
        result["backend"] = backend()
    except ReaderError as exc:
        result["reason"] = str(exc)
    if binary is None:
        result["reason"] = "lina-store-reader was not found on PATH"
        return result
    try:
        dsn = _store_dsn()
    except ReaderError:
        dsn = ""
    result["store_configured"] = bool(dsn)
    try:
        _client.request(Request(
            agent_id=agent_id_for(get_hermes_home() / "state.db"), query="lina-store-reader-doctor",
            sources=["agent"] if dsn else [], limit=1, authors=None, speakers=None,
            disabled_sources=["mail", "slack"], session_id=None,
        ), dsn, binary=binary)
    except ReaderError as exc:
        result["reason"] = str(exc)
        return result
    finally:
        if result["backend"] == "python":
            close()
    if not dsn:
        result["reason"] = "the memory store connection is not configured"
    result["ok"] = result["reason"] is None
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description="Check the Lina memory store reader.")
    parser.add_argument("command", choices=("status", "doctor"), nargs="?", default="status")
    parser.parse_args()
    result = status()
    print(json.dumps(result))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
