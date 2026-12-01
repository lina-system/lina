"""Persistent JSON-lines client for the Rust lexical memory reader."""

from __future__ import annotations

import argparse
import atexit
import hashlib
import io
import json
import logging
import os
import queue
import subprocess
import threading
import time
import tomllib
from collections import OrderedDict
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager, suppress
from contextvars import Context
from datetime import datetime
from pathlib import Path
from typing import Literal, TypedDict

from agent.memory_provider import ctx_bound, spawn_context_thread
from hermes_platform.resolver import LookupContext, locate_command
from hermes_state_store import MemoryRow, MessageStore, StoreUnavailableError, _memory_row

logger = logging.getLogger(__name__)
_BINARY = "lina-store-reader"
_ROOT = Path(__file__).resolve().parents[3]
_TIMEOUT = 12.0
_MAX_STORES = 8


class ReaderError(RuntimeError):
    """A reader failure with a message safe to log or return to the caller."""


class _StartError(ReaderError):
    """The executable could not start; no store read was attempted."""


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
    version: str | None
    sha256: str | None
    store_configured: bool | None
    ok: bool
    reason: str | None


def _preference() -> Literal["auto", "rust", "python"]:
    from hermes_cli.config_effective import load_user_config_effective

    memory = load_user_config_effective().get("memory", {})
    selected = memory.get("store_reader", "auto") if isinstance(memory, dict) else None
    if selected in ("auto", "rust", "python"):
        return selected
    raise ReaderError("memory.store_reader must be auto, rust or python")


def backend() -> Literal["rust", "python"]:
    selected = _preference()
    if selected == "auto":
        if resolve_binary() is not None:
            return "rust"
        _client.warn_once(ReaderError("lina-store-reader was not found, using Python"), category="fallback")
        return "python"
    return selected


def resolve_binary() -> str | None:
    """Prefer the service PATH, then the managed install."""
    from hermes_constants import get_default_hermes_root

    # Relative and empty entries would name the checkout or the caller's working directory.
    path = os.pathsep.join(entry for entry in os.get_exec_path() if os.path.isabs(entry))
    found = locate_command(_BINARY, LookupContext(path=path), known_dirs=(str(get_default_hermes_root() / "bin"),)).command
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


def _work(jobs: queue.SimpleQueue[Callable[[], None] | None]) -> None:
    while (job := jobs.get()) is not None:
        job()
        del job


class _Channel:
    """Exclusive pipe and blocking I/O worker for one leased child."""

    def __init__(self) -> None:
        self._proc: subprocess.Popen[bytes] | None = None
        self._jobs: queue.SimpleQueue[Callable[[], None] | None] = queue.SimpleQueue()
        self._worker: threading.Thread | None = None

    def close(self, *, inherited: bool = False) -> None:
        proc, self._proc = self._proc, None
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
            if self._worker is not None:
                self._jobs.put(None)
                self._worker.join(timeout=0.25)
                self._worker = None
                self._jobs = queue.SimpleQueue()

    def _start(self, dsn: str, binary: str | None) -> subprocess.Popen[bytes]:
        if self._proc is not None and self._proc.poll() is None:
            return self._proc
        self.close()
        binary = binary or resolve_binary()
        if binary is None:
            raise _StartError("lina-store-reader was not found")
        env = {"PATH": os.environ.get("PATH", os.defpath), "LINA_STORE_DSN": dsn}
        if system_root := os.environ.get("SystemRoot"):
            env["SystemRoot"] = system_root
        try:
            self._proc = subprocess.Popen(
                [binary, "serve"], cwd=_ROOT, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, bufsize=0,
            )
        except (OSError, ValueError):
            raise _StartError("could not start lina-store-reader serve") from None
        return self._proc

    def request(self, request: Request, dsn: str, binary: str | None, deadline: float) -> list[MemoryRow]:
        payload = (json.dumps(request) + "\n").encode("utf-8")
        proc = self._start(dsn, binary)
        if self._worker is None:
            worker = Context().run(spawn_context_thread, _work, name="lina-store-reader", args=(self._jobs,))
            worker.start()
            self._worker = worker
        reply: queue.Queue[bytes | ReaderError] = queue.Queue(maxsize=1)
        self._jobs.put(ctx_bound(lambda: _exchange(proc, payload, reply)))
        try:
            result = reply.get(timeout=max(0.0, deadline - time.monotonic()))
        except queue.Empty:
            raise ReaderError("Rust store reader did not reply before the deadline") from None
        if isinstance(result, ReaderError):
            raise result
        return _decode(result)


class _Client:
    """Eight connections bound the process, thread and database cost of idle stores."""

    def __init__(self) -> None:
        self._available = threading.Condition()
        self._channels: OrderedDict[str, _Channel] = OrderedDict()
        self._busy: dict[str, object] = {}
        self._warned: set[str] = set()

    def after_fork(self) -> None:
        for channel in self._channels.values():
            channel.close(inherited=True)
        self.__init__()

    def close(self, dsn: str | None = None) -> None:
        with self._available:
            keys = list(self._channels) if dsn is None else [dsn]
        for key in keys:
            with self._available:
                if not self._available.wait_for(lambda: key not in self._busy, timeout=_TIMEOUT + 0.5):
                    continue
                channel = self._channels.pop(key, None)
                self._available.notify_all()
            if channel is not None:
                channel.close()

    def warn_once(self, error: ReaderError, *, category: Literal["fallback", "failure"] = "failure") -> None:
        with self._available:
            if category in self._warned:
                return
            self._warned.add(category)
        logger.warning("brain_search: %s. Run python -m plugins.memory.lina.store_reader doctor", error)

    @contextmanager
    def _lease(self, dsn: str) -> Iterator[_Channel]:
        lease, evicted = object(), None
        try:
            with self._available:
                def ready() -> bool:
                    return dsn not in self._busy and len(self._busy) < _MAX_STORES

                if not self._available.wait_for(ready, timeout=_TIMEOUT):
                    raise ReaderError("timed out waiting for the Rust store reader")
                if dsn not in self._channels:
                    if len(self._channels) == _MAX_STORES:
                        oldest = next(key for key in self._channels if key not in self._busy)
                        evicted = self._channels.pop(oldest)
                    self._channels[dsn] = _Channel()
                channel = self._channels[dsn]
                self._channels.move_to_end(dsn)
                self._busy[dsn] = lease
            if evicted is not None:
                evicted.close()
            yield channel
        finally:
            with self._available:
                if self._busy.get(dsn) is lease:
                    del self._busy[dsn]
                self._available.notify_all()

    def request(self, request: Request, dsn: str, *, binary: str | None = None) -> list[MemoryRow]:
        with self._lease(dsn) as channel:
            try:
                return channel.request(request, dsn, binary, time.monotonic() + _TIMEOUT)
            except BaseException:
                channel.close()
                raise


_client = _Client()
atexit.register(_client.close)
if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_client.after_fork)


def warn_once(error: ReaderError) -> None:
    _client.warn_once(error)


def close() -> None:
    _client.close()


def close_store(store: MessageStore) -> None:
    try:
        dsn = _store_dsn(getattr(store, "_dsn", None))
    except ReaderError:
        return
    _client.close(dsn)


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

    request = Request(
        agent_id=store.agent_id, query=query, sources=sources, limit=limit, authors=authors, speakers=speakers,
        disabled_sources=disabled_sources() if enabled() else ("mail", "slack"), session_id=session_id,
    )
    try:
        return _client.request(request, _store_dsn(store._dsn))
    except _StartError as exc:
        if _preference() != "auto":
            raise
        _client.warn_once(ReaderError(f"{exc}, using Python"), category="fallback")
        return store.search_memory(query, sources=sources, limit=limit, authors=authors, speakers=speakers)


def _installed_version(binary: Path) -> str | None:
    from hermes_constants import get_default_hermes_root

    root = get_default_hermes_root()
    if binary.resolve().parent != (root / "bin").resolve():
        return None
    try:
        with (root / ".crates.toml").open("rb") as receipt:
            packages = tomllib.load(receipt).get("v1", {})
    except (OSError, ValueError):
        return None
    if not isinstance(packages, dict):
        return None
    for package, files in packages.items():
        fields = package.split()
        if len(fields) >= 2 and fields[0] == _BINARY and isinstance(files, list) and binary.name in files:
            return fields[1]
    return None


def status() -> ReaderStatus:
    """Check the configured backend and probe the Rust binary even when Python is selected."""
    from hermes_constants import get_hermes_home
    from hermes_state_store import agent_id_for

    binary = resolve_binary()
    result = ReaderStatus(backend="invalid", binary=binary, version=None, sha256=None,
                          store_configured=None, ok=False, reason=None)
    try:
        result["backend"] = backend()
    except ReaderError as exc:
        result["reason"] = str(exc)
    if binary is None:
        result["reason"] = "lina-store-reader was not found"
        return result
    result["version"] = _installed_version(Path(binary))
    with suppress(OSError), open(binary, "rb") as stream:
        result["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
    try:
        dsn = _store_dsn()
    except ReaderError:
        dsn = ""
    result["store_configured"] = bool(dsn)
    probe = _Client()
    try:
        probe.request(Request(
            agent_id=agent_id_for(get_hermes_home() / "state.db"), query="lina-store-reader-doctor",
            sources=["agent"] if dsn else [], limit=1, authors=None, speakers=None,
            disabled_sources=["mail", "slack"], session_id=None,
        ), dsn, binary=binary)
    except ReaderError as exc:
        result["reason"] = str(exc)
        if isinstance(exc, _StartError) and result["backend"] == "rust" and _preference() == "auto":
            result.update(backend="python", reason=f"{exc}, using Python")
        return result
    finally:
        probe.close()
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
