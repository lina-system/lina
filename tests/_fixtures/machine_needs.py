"""What a test needs from the machine: ``@pytest.mark.needs("docker")``.

A test that needs something the suite cannot bring itself (a tool on PATH, a running
service) says so with the marker. Where the need is missing the test is skipped with
that reason, on any machine, instead of failing for a cause that is not the code under
test. ``scripts/run_tests_parallel.py`` reads the same table: its summary lists the needs
that skipped tests, and a lane that promises a need with ``--provides`` fails before any
test runs when the need is missing, so a skip cannot hide a test on every lane.

A test that only needs an *answer* (is this a container, is there a service manager)
patches that answer instead of declaring a need: it then runs everywhere.
"""

from __future__ import annotations

import functools
import os
import shutil
import subprocess
from typing import Callable, Optional


def _on_path(*tools: str) -> Callable[[], Optional[str]]:
    def probe() -> Optional[str]:
        absent = [tool for tool in tools if shutil.which(tool) is None]
        return f"{' and '.join(absent)} not on PATH" if absent else None

    return probe


def _docker() -> Optional[str]:
    if shutil.which("docker") is None:
        return "docker not on PATH"
    try:
        done = subprocess.run(["docker", "info"], capture_output=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return f"docker info did not answer: {exc}"
    return None if done.returncode == 0 else "docker info found no running daemon"


def _systemd() -> Optional[str]:
    if shutil.which("systemctl") is None:
        return "systemctl not on PATH"
    # sd_booted(3): the directory exists only while systemd is the running init.
    return None if os.path.isdir("/run/systemd/system") else "systemd is not the running init"


# Each probe returns why the need is missing, or None when the machine has it.
NEEDS: dict[str, Callable[[], Optional[str]]] = {
    "docker": _docker,
    "gh": _on_path("gh"),
    "node": _on_path("node", "npm"),
    "systemd": _systemd,
    "tmux": _on_path("tmux"),
}


@functools.cache
def missing(need: str) -> Optional[str]:
    """Why *need* is missing on this machine, or None when it is there."""
    return NEEDS[need]()


def needs_gate_reason(item) -> Optional[str]:
    """Skip reason when the machine lacks something the item's needs() markers name."""
    # Imported here so CI scripts can read NEEDS without pytest installed.
    import pytest

    for mark in item.iter_markers("needs"):
        unknown = [repr(need) for need in mark.args if need not in NEEDS]
        # A misspelt need is a collection error, never a skip: needs("dokcer") would
        # otherwise run the test on machines without Docker.
        if unknown or mark.kwargs or not mark.args:
            raise pytest.UsageError(
                f"{item.nodeid}: needs() takes one or more of {', '.join(sorted(NEEDS))}; "
                f"got {', '.join(unknown) or 'no need'}"
                + (f" and keyword(s) {sorted(mark.kwargs)}" if mark.kwargs else "")
            )
        for need in mark.args:
            why = missing(need)
            if why is not None:
                return f"needs({need}): {why}"
    return None
