#!/usr/bin/env python3
"""Multi-worktree local port, state-dir, and PID registry with recycled-PID protection.

    python3 scripts/dev/worktree_registry.py [--registry-dir <path>] <subcommand> ...

Subcommands:
    allocate      --worktree <path> --service <name> [--service <name>...] [--port-range START:END]
    register-pid  --worktree <path> --name <svc> --pid <pid>
    status        [--worktree <path>]
    stop          --worktree <path>
    forget        --worktree <path>
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterator

DEFAULT_PORT_START = 41000
DEFAULT_PORT_END = 49999
_STOP_WAIT_SECONDS = 2.0
_STOP_POLL_SECONDS = 0.05

_THREAD_LOCKS_GUARD = threading.Lock()
_THREAD_LOCKS: dict[str, threading.Lock] = {}


@dataclass(frozen=True)
class ProcessRecord:
    name: str
    pid: int
    start_time: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "pid": self.pid,
            "start_time": self.start_time,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ProcessRecord:
        return cls(
            name=str(data["name"]),
            pid=int(data["pid"]),
            start_time=str(data["start_time"]),
        )


@dataclass(frozen=True)
class WorktreeLease:
    worktree: str
    worktree_id: str
    ports: dict[str, int]
    state_dir: str
    processes: tuple[ProcessRecord, ...]
    created_at: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "worktree": self.worktree,
            "worktree_id": self.worktree_id,
            "ports": dict(sorted(self.ports.items())),
            "state_dir": self.state_dir,
            "processes": [p.to_dict() for p in self.processes],
            "created_at": self.created_at,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> WorktreeLease:
        return cls(
            worktree=str(data["worktree"]),
            worktree_id=str(data["worktree_id"]),
            ports={str(k): int(v) for k, v in (data.get("ports") or {}).items()},
            state_dir=str(data["state_dir"]),
            processes=tuple(ProcessRecord.from_dict(item) for item in (data.get("processes") or ())),
            created_at=str(data["created_at"]),
        )


def resolve_registry_dir(explicit: str | Path | None = None) -> Path:
    if explicit:
        return Path(os.path.realpath(str(explicit)))
    env_dir = os.environ.get("LINA_DEV_REGISTRY_DIR")
    if env_dir:
        return Path(os.path.realpath(env_dir))
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Caches" / "lina-dev-registry"
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = Path(xdg) if xdg else (Path.home() / ".cache")
    return base / "lina-dev-registry"


def canonical_worktree(path: str | Path) -> tuple[str, str]:
    real = os.path.realpath(str(path))
    worktree_id = hashlib.sha256(real.encode("utf-8")).hexdigest()[:12]
    return real, worktree_id


def _leases_dir(registry_dir: Path) -> Path:
    return registry_dir / "leases"


def _lease_path(registry_dir: Path, worktree_id: str) -> Path:
    return _leases_dir(registry_dir) / f"{worktree_id}.json"


def _state_dir(registry_dir: Path, worktree_id: str) -> Path:
    return registry_dir / "state" / worktree_id


def _thread_lock_for(lock_path: Path) -> threading.Lock:
    key = str(lock_path)
    with _THREAD_LOCKS_GUARD:
        lock = _THREAD_LOCKS.get(key)
        if lock is None:
            lock = threading.Lock()
            _THREAD_LOCKS[key] = lock
        return lock


@contextlib.contextmanager
def _registry_lock(registry_dir: Path) -> Iterator[None]:
    registry_dir.mkdir(parents=True, exist_ok=True)
    lock_path = registry_dir / ".registry.lock"
    tlock = _thread_lock_for(lock_path)
    with tlock:
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.parent / f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp"
    encoded = (json.dumps(payload, indent=2) + "\n").encode("utf-8")
    fd = os.open(tmp_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(encoded)
            fh.flush()
            os.fsync(fh.fileno())
    except BaseException:
        with contextlib.suppress(OSError):
            tmp_path.unlink()
        raise
    os.replace(tmp_path, path)


def get_process_start_time(pid: int) -> str | None:
    """Return the OS start timestamp (`lstart`) for a live non-zombie POSIX process, or None."""
    if pid <= 0:
        return None
    env = {**os.environ, "LC_ALL": "C"}
    proc = subprocess.run(
        ["ps", "-o", "stat=,lstart=", "-p", str(pid)],
        check=False,
        capture_output=True,
        text=True,
        env=env,
    )
    if proc.returncode != 0:
        return None
    line = proc.stdout.strip()
    if not line:
        return None
    parts = line.split(None, 1)
    if len(parts) < 2:
        return None
    stat, lstart = parts[0], parts[1].strip()
    if "Z" in stat or not lstart:
        return None
    return lstart


def inspect_process(record: ProcessRecord) -> str:
    """Classify a recorded process as 'live', 'gone', or 'recycled'."""
    live_start = get_process_start_time(record.pid)
    if live_start is None:
        return "gone"
    if live_start == record.start_time:
        return "live"
    return "recycled"


def is_lease_stale(lease: WorktreeLease) -> bool:
    """A lease with registered processes is stale once none of its recorded PIDs remain live."""
    if not lease.processes:
        return False
    return all(inspect_process(rec) != "live" for rec in lease.processes)


def _read_lease(path: Path) -> WorktreeLease | None:
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, KeyError, TypeError, ValueError):
        return None
    return WorktreeLease.from_dict(raw)


def _load_all_leases(registry_dir: Path) -> list[WorktreeLease]:
    ldir = _leases_dir(registry_dir)
    if not ldir.is_dir():
        return []
    leases: list[WorktreeLease] = []
    for path in sorted(ldir.glob("*.json")):
        lease = _read_lease(path)
        if lease is not None:
            leases.append(lease)
    return leases


def _port_is_bindable(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        try:
            sock.bind(("127.0.0.1", port))
        except OSError:
            return False
        return True


def _pick_free_port(reserved: set[int], start: int, end: int) -> int:
    for port in range(start, end + 1):
        if port in reserved:
            continue
        if _port_is_bindable(port):
            return port
    raise RuntimeError(f"No free port available in range {start}:{end}")


def allocate(
    worktree: str | Path,
    services: list[str],
    *,
    registry_dir: Path,
    port_range: tuple[int, int] = (DEFAULT_PORT_START, DEFAULT_PORT_END),
) -> WorktreeLease:
    unique_services = list(dict.fromkeys(s.strip() for s in services if s.strip()))
    if not unique_services:
        raise ValueError("At least one --service name is required")
    start_port, end_port = port_range
    if start_port <= 0 or end_port < start_port or end_port > 65535:
        raise ValueError(f"Invalid port range {start_port}:{end_port}")

    real_wt, wt_id = canonical_worktree(worktree)
    state_dir = _state_dir(registry_dir, wt_id)

    with _registry_lock(registry_dir):
        all_leases = _load_all_leases(registry_dir)
        existing: WorktreeLease | None = None
        reserved_ports: set[int] = set()

        for lease in all_leases:
            if lease.worktree_id == wt_id:
                existing = lease
                continue
            if not is_lease_stale(lease):
                reserved_ports.update(lease.ports.values())

        # Renewing a lease starts a new service generation: drop records whose
        # process is gone or recycled, or the renewed lease is stale on arrival
        # and its ports get handed to the next worktree.
        live_processes = (
            tuple(rec for rec in existing.processes if inspect_process(rec) == "live")
            if existing is not None
            else ()
        )
        running = {rec.name for rec in live_processes}

        ports: dict[str, int] = {}
        if existing is not None:
            for svc, port in existing.ports.items():
                if port in reserved_ports:
                    continue
                # A running service holds its own port; for an exited one another
                # program may have bound the port since the lease was written.
                if svc in running or _port_is_bindable(port):
                    ports[svc] = port
                    reserved_ports.add(port)

        for svc in unique_services:
            if svc in ports:
                continue
            chosen = _pick_free_port(reserved_ports, start_port, end_port)
            ports[svc] = chosen
            reserved_ports.add(chosen)

        state_dir.mkdir(parents=True, exist_ok=True)
        lease = WorktreeLease(
            worktree=real_wt,
            worktree_id=wt_id,
            ports=ports,
            state_dir=str(state_dir),
            processes=live_processes,
            created_at=existing.created_at if existing is not None else datetime.now(timezone.utc).isoformat(),
        )
        _atomic_write_json(_lease_path(registry_dir, wt_id), lease.to_dict())
        return lease


def register_pid(
    worktree: str | Path,
    name: str,
    pid: int,
    *,
    registry_dir: Path,
) -> WorktreeLease:
    start_time = get_process_start_time(pid)
    if start_time is None:
        raise RuntimeError(f"PID {pid} is not running")

    _, wt_id = canonical_worktree(worktree)
    lpath = _lease_path(registry_dir, wt_id)

    with _registry_lock(registry_dir):
        existing = _read_lease(lpath)
        if existing is None:
            raise RuntimeError(f"No lease found for worktree {worktree}; run allocate first")
        kept = [rec for rec in existing.processes if rec.name != name]
        kept.append(ProcessRecord(name=name, pid=pid, start_time=start_time))
        updated = WorktreeLease(
            worktree=existing.worktree,
            worktree_id=existing.worktree_id,
            ports=existing.ports,
            state_dir=existing.state_dir,
            processes=tuple(kept),
            created_at=existing.created_at,
        )
        _atomic_write_json(lpath, updated.to_dict())
        return updated


def _annotate_lease(lease: WorktreeLease) -> dict[str, Any]:
    annotated_procs = [
        {
            "name": rec.name,
            "pid": rec.pid,
            "start_time": rec.start_time,
            "state": inspect_process(rec),
        }
        for rec in lease.processes
    ]
    stale = bool(annotated_procs) and all(p["state"] != "live" for p in annotated_procs)
    data = lease.to_dict()
    data["processes"] = annotated_procs
    data["stale"] = stale
    return data


def get_status(
    *,
    registry_dir: Path,
    worktree: str | Path | None = None,
) -> dict[str, Any] | list[dict[str, Any]]:
    if worktree is not None:
        _, wt_id = canonical_worktree(worktree)
        lease = _read_lease(_lease_path(registry_dir, wt_id))
        if lease is None:
            raise KeyError(f"No lease found for worktree {worktree}")
        return _annotate_lease(lease)
    return [_annotate_lease(lease) for lease in _load_all_leases(registry_dir)]


def _wait_until_gone(record: ProcessRecord, timeout: float = _STOP_WAIT_SECONDS) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if inspect_process(record) != "live":
            return True
        time.sleep(_STOP_POLL_SECONDS)
    return inspect_process(record) != "live"


def stop_worktree(
    worktree: str | Path,
    *,
    registry_dir: Path,
    wait_seconds: float = _STOP_WAIT_SECONDS,
) -> tuple[dict[str, Any], int]:
    real_wt, wt_id = canonical_worktree(worktree)
    lpath = _lease_path(registry_dir, wt_id)

    with _registry_lock(registry_dir):
        lease = _read_lease(lpath)
        if lease is None:
            return (
                {
                    "worktree": real_wt,
                    "worktree_id": wt_id,
                    "stopped": [],
                    "already_gone": [],
                    "still_alive": [],
                    "refused_recycled": [],
                },
                0,
            )

        stopped: list[dict[str, Any]] = []
        already_gone: list[dict[str, Any]] = []
        still_alive: list[dict[str, Any]] = []
        refused_recycled: list[dict[str, Any]] = []
        remaining: list[ProcessRecord] = []

        for rec in lease.processes:
            state = inspect_process(rec)
            if state == "live":
                try:
                    os.kill(rec.pid, signal.SIGTERM)
                except ProcessLookupError:
                    already_gone.append(rec.to_dict())
                else:
                    if _wait_until_gone(rec, timeout=wait_seconds):
                        stopped.append(rec.to_dict())
                    else:
                        still_alive.append(rec.to_dict())
                        remaining.append(rec)
            elif state == "gone":
                already_gone.append(rec.to_dict())
            else:
                refused_recycled.append(rec.to_dict())
                remaining.append(rec)

        updated = WorktreeLease(
            worktree=lease.worktree,
            worktree_id=lease.worktree_id,
            ports=lease.ports,
            state_dir=lease.state_dir,
            processes=tuple(remaining),
            created_at=lease.created_at,
        )
        _atomic_write_json(lpath, updated.to_dict())

    result = {
        "worktree": lease.worktree,
        "worktree_id": lease.worktree_id,
        "stopped": stopped,
        "already_gone": already_gone,
        "still_alive": still_alive,
        "refused_recycled": refused_recycled,
    }
    return result, (1 if (refused_recycled or still_alive) else 0)


def forget_worktree(
    worktree: str | Path,
    *,
    registry_dir: Path,
) -> dict[str, Any]:
    real_wt, wt_id = canonical_worktree(worktree)
    lpath = _lease_path(registry_dir, wt_id)
    with _registry_lock(registry_dir):
        removed = False
        if lpath.exists():
            lpath.unlink()
            removed = True
    return {"worktree": real_wt, "worktree_id": wt_id, "removed": removed}


def _parse_port_range(raw: str) -> tuple[int, int]:
    start_s, sep, end_s = raw.partition(":")
    if not sep or not start_s.isdigit() or not end_s.isdigit():
        raise argparse.ArgumentTypeError("port range must be START:END")
    return int(start_s), int(end_s)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Safe multi-worktree local port, state-dir, and PID registry.",
    )
    parser.add_argument(
        "--registry-dir",
        default=None,
        help="Override registry directory (defaults to LINA_DEV_REGISTRY_DIR or user cache dir).",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_alloc = sub.add_parser("allocate", help="Allocate disjoint ports and a state dir for a worktree.")
    p_alloc.add_argument("--worktree", required=True)
    p_alloc.add_argument("--service", action="append", required=True)
    p_alloc.add_argument(
        "--port-range",
        type=_parse_port_range,
        default=(DEFAULT_PORT_START, DEFAULT_PORT_END),
        help="Inclusive port range START:END (default: 41000:49999).",
    )

    p_reg = sub.add_parser("register-pid", help="Record a live service PID and its OS start timestamp.")
    p_reg.add_argument("--worktree", required=True)
    p_reg.add_argument("--name", required=True)
    p_reg.add_argument("--pid", type=int, required=True)

    p_status = sub.add_parser("status", help="Inspect recorded leases and live/gone/recycled process states.")
    p_status.add_argument("--worktree", default=None)

    p_stop = sub.add_parser("stop", help="Send SIGTERM to live processes; refuse recycled PIDs.")
    p_stop.add_argument("--worktree", required=True)

    p_forget = sub.add_parser("forget", help="Remove a worktree lease file from the registry.")
    p_forget.add_argument("--worktree", required=True)

    args = parser.parse_args(argv)
    reg_dir = resolve_registry_dir(args.registry_dir)

    try:
        if args.command == "allocate":
            lease = allocate(args.worktree, args.service, registry_dir=reg_dir, port_range=args.port_range)
            print(json.dumps(lease.to_dict(), indent=2))
            return 0
        if args.command == "register-pid":
            lease = register_pid(args.worktree, args.name, args.pid, registry_dir=reg_dir)
            print(json.dumps(lease.to_dict(), indent=2))
            return 0
        if args.command == "status":
            report = get_status(registry_dir=reg_dir, worktree=args.worktree)
            print(json.dumps(report, indent=2))
            return 0
        if args.command == "stop":
            report, rc = stop_worktree(args.worktree, registry_dir=reg_dir)
            print(json.dumps(report, indent=2))
            if report["refused_recycled"]:
                print(
                    "worktree_registry: refused to signal recycled PID(s); inspect status before retrying",
                    file=sys.stderr,
                )
            if report["still_alive"]:
                print(
                    "worktree_registry: process(es) survived SIGTERM and remain recorded; inspect status",
                    file=sys.stderr,
                )
            return rc
        if args.command == "forget":
            report = forget_worktree(args.worktree, registry_dir=reg_dir)
            print(json.dumps(report, indent=2))
            return 0
    except (KeyError, RuntimeError, ValueError) as exc:
        print(f"worktree_registry: {exc}", file=sys.stderr)
        return 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
