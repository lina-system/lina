"""Cross-process holders of a shared-profile Chromium (``tools/browser_launcher.py``).

A persistent profile (``browser.user_data_dir``, the Bot Desktop profile, the real-profile copy) has ONE
Chromium, launched by whichever Hermes process got there first; every other process attaches to it. Each
attacher leaves a lease beside the launch record in the profile's private state dir (per OS user, so every
Hermes home pinning the dir sees the same leases: ``browser_launcher._shared_profiles_root``). The process holding
the record (the launcher, or whoever it was handed to) stops the browser on exit only when no other live
Hermes process holds a lease; otherwise it hands the record to one of them, so the LAST holder stops it. A
holder that crashed is dropped once its pid and start time no longer match, never on the pid alone.

A pid means something only inside the PID namespace and boot that wrote it (a ``HERMES_HOME`` shared by a
container gateway and a host CLI): every record, lease and throwaway-dir name carries the writer's
:func:`ns_identity`, and one from another namespace or boot, or one lacking it, is never judged dead. A lease is
keyed by the record of the browser it holds, whichever namespace wrote that record; only its holder part carries
the lease writer's tag, so a launcher finds every holder whatever namespace it attached from.

Every decision runs under the records dir's lock: a lease written while another process decides cannot be
missed. Siblings late-import the facade (its ``_pid_alive`` / ``_start_time`` are the patched seams).
"""

from __future__ import annotations

import contextlib
import functools
import hashlib
import json
import logging
import os
from pathlib import Path
from typing import Iterator, Optional

logger = logging.getLogger(__name__)

_LOCK_NAME = ".holders.lock"


@functools.cache
def ns_identity() -> Optional[str]:
    """This process's PID namespace and boot (Linux: the pid-namespace inode + the kernel boot id); None where
    neither is readable (no ``/proc``), which then matches only another None."""
    try:
        ino = os.stat("/proc/self/ns/pid").st_ino
        boot = Path("/proc/sys/kernel/random/boot_id").read_text(encoding="ascii").strip()
    except OSError:
        return None
    return f"{ino}:{boot}"


def ns_tag() -> str:
    """The name suffix of this namespace's records, leases and throwaway dirs (``""`` without an identity)."""
    identity = ns_identity()
    return f"-n{hashlib.sha256(identity.encode()).hexdigest()[:12]}" if identity else ""


def same_namespace(data: dict) -> bool:
    """A record or lease written in this PID namespace and boot: only then do its pids name processes here."""
    return data.get("ns") == ns_identity()


def held_here(data: dict, pid_field: str) -> bool:
    return data.get(pid_field) == os.getpid() and same_namespace(data)


def _lock_posix(fd: int, blocking: bool) -> bool:
    import fcntl
    try:
        fcntl.flock(fd, fcntl.LOCK_EX if blocking else fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


@contextlib.contextmanager
def records_lock(records: Path, *, blocking: bool = True) -> Iterator[bool]:
    """Exclusive, cross-process lock on ``records`` (a private launcher state dir); yields whether it is held
    (always True when ``blocking``). Never nested: two locks on one file in one process are two open file
    descriptions, and the second would wait forever."""
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(records / _LOCK_NAME, flags, 0o600)
    try:
        yield _lock_posix(fd, blocking)
    finally:
        os.close(fd)


def _lease_path(record: Path, holder_pid: int) -> Path:
    return record.with_name(f"{record.stem}@{holder_pid}{ns_tag()}.lease")


def _load(path: Path) -> Optional[dict]:
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        data = None
    if isinstance(data, dict):
        return data
    path.unlink(missing_ok=True)
    return None


def process_alive(pid, start_time) -> bool:
    """``pid`` is still the process that wrote a record or lease: alive, and with the recorded start time
    (a recycled pid has another one)."""
    from tools import browser_launcher as launcher
    if not isinstance(pid, int) or not launcher._pid_alive(pid):
        return False
    return start_time is None or launcher._start_time(pid) == start_time


def write_lease(record: Path, browser) -> None:
    """This process holds ``browser`` (caller holds :func:`records_lock`)."""
    from tools import browser_launcher as launcher
    from utils import atomic_json_write
    me = os.getpid()
    atomic_json_write(_lease_path(record, me), {
        "holder_pid": me, "holder_start_time": launcher._start_time(me), "pid": browser.pid,
        "start_time": browser.start_time, "user_data_dir": browser.user_data_dir, "ns": ns_identity()}, indent=None)


def drop_lease(record: Path) -> None:
    _lease_path(record, os.getpid()).unlink(missing_ok=True)


def _holder_gone(lease: dict) -> bool:
    """Proven gone: written in this namespace and boot, and its pid + start time no longer match."""
    return same_namespace(lease) and not process_alive(lease.get("holder_pid"), lease.get("holder_start_time"))


def other_live_holders(record: Path, browser_start_time) -> list[dict]:
    """Leases of OTHER live processes on the browser ``record`` names (caller holds :func:`records_lock`).
    A lease of a dead holder, or one naming an earlier browser on the same pid (another start time, from whichever
    namespace that knew it), is removed; one from another namespace counts as live (its holder cannot be checked
    from here)."""
    holders = []
    for path in sorted(record.parent.glob(f"{record.stem}@*.lease")):
        lease = _load(path)
        if lease is None or held_here(lease, "holder_pid"):
            continue
        other_launch = lease.get("start_time") != browser_start_time and (
            same_namespace(lease) or lease.get("start_time") is not None)
        if other_launch or _holder_gone(lease):
            path.unlink(missing_ok=True)
            continue
        holders.append(lease)
    return holders


def drop_dead_leases(records: Path) -> None:
    """Leases whose holder is gone (caller holds :func:`records_lock`): a lease outlives its launch record when
    the browser died while its holder crashed."""
    for path in records.glob("*.lease"):
        lease = _load(path)
        if lease is not None and _holder_gone(lease):
            path.unlink(missing_ok=True)


def successor(holders: list[dict]) -> Optional[dict]:
    """The live holder a record can be handed to: one in this namespace (a pid from another one names nobody
    here, so a record handed there could never be stopped nor reaped from here)."""
    return next((h for h in holders if same_namespace(h)), None)


def hand_over(record: Path, data: dict, holder: dict) -> None:
    """Make ``holder`` the record's owner: every reaper now sees a live owner, and the holder stops the
    browser when it is the last one out."""
    from utils import atomic_json_write
    atomic_json_write(record, {**data, "owner_pid": holder["holder_pid"],
                               "owner_start_time": holder.get("holder_start_time")}, indent=None)
    logger.info("browser: Chromium pid %s is still used by Hermes pid %s; handed it over instead of stopping it",
                data.get("pid"), holder["holder_pid"])
