"""Unit tests for hermes_cli.win_pty_bridge — ConPTY byte forwarding.

Drives ``WinPtyBridge`` with fake ConPTY processes and checks the platform
fallback (``PtyUnavailableError``), so the import surface stays exercised on
every OS. The bridge is the ConPTY backend behind the dashboard ``/chat`` tab —
see ``hermes_cli/web_server.py`` ``/api/pty`` handler.
"""

from __future__ import annotations

import asyncio
import logging
import threading
from unittest.mock import patch

import pytest

# WinPtyBridge can be imported on every platform — ``is_available`` just
# returns False when pywinpty isn't usable.  Importing the module itself
# must never raise, otherwise the web_server import branch becomes a trap.
from hermes_cli import win_pty_bridge
from hermes_cli.win_pty_bridge import PtyUnavailableError, WinPtyBridge
from tests.waiting import async_wait_until


class _HealthyProc:
    """A ConPTY whose input never wedges."""

    pid = 1

    def __init__(self):
        self.written = []
        self.terminated = threading.Event()

    def write(self, text):
        self.written.append(text)

    def terminate(self, force=False):
        self.terminated.set()


# ---------------------------------------------------------------------------
# Cross-platform fallback semantics
# ---------------------------------------------------------------------------


class TestWinPtyBridgeUnavailable:
    """Module-level surface that must stay importable on every OS so the
    web_server platform branch doesn't blow up at import time when pywinpty
    is missing or the host isn't Windows."""



    @pytest.mark.asyncio
    async def test_write_has_nonblocking_async_contract(self):
        class _FakeProc:
            pid = 1

            def __init__(self):
                self.written = []

            def write(self, text):
                self.written.append(text)

        proc = _FakeProc()
        bridge = WinPtyBridge(proc)

        assert await bridge.write(b"hello") is True
        assert proc.written == ["hello"]

    @pytest.mark.asyncio
    async def test_write_timeout_terminates_conpty_and_reaps_worker(self):
        class _BlockingProc:
            pid = 1

            def __init__(self):
                self.write_started = threading.Event()
                self.release_write = threading.Event()
                self.write_finished = threading.Event()
                self.terminated = threading.Event()

            def write(self, _text):
                self.write_started.set()
                self.release_write.wait(timeout=2.0)
                self.write_finished.set()

            def terminate(self, force=False):
                assert force is True
                self.terminated.set()
                self.release_write.set()

        proc = _BlockingProc()
        bridge = WinPtyBridge(proc)

        assert await bridge.write(b"blocked", timeout=0.01) is False
        assert proc.write_started.is_set()
        assert proc.terminated.is_set()
        assert proc.write_finished.is_set()
        assert bridge._closed is True

    @pytest.mark.asyncio
    async def test_cancelled_write_keeps_healthy_conpty_alive(self):
        """A socket dropping mid-write is not a wedged child: the PTY outlives
        its socket by design, so a write that lands within the grace window
        must not terminate the process."""
        class _SlowProc:
            pid = 1

            def __init__(self):
                self.release_write = threading.Event()
                self.terminated = threading.Event()

            def write(self, _text):
                self.release_write.wait(timeout=2.0)

            def terminate(self, force=False):
                self.terminated.set()

        proc = _SlowProc()
        bridge = WinPtyBridge(proc)
        task = asyncio.create_task(bridge.write(b"x"))
        await asyncio.sleep(0.05)
        task.cancel()
        proc.release_write.set()  # the child drains right after the socket left
        with pytest.raises(asyncio.CancelledError):
            await task
        assert not proc.terminated.is_set()
        assert bridge._closed is False

    @pytest.mark.asyncio
    async def test_cancelled_write_that_never_lands_terminates_conpty(self):
        class _WedgedProc:
            pid = 1

            def __init__(self):
                self.release_write = threading.Event()
                self.terminated = threading.Event()

            def write(self, _text):
                self.release_write.wait(timeout=5.0)

            def terminate(self, force=False):
                self.terminated.set()
                self.release_write.set()

        proc = _WedgedProc()
        bridge = WinPtyBridge(proc)
        with patch.object(win_pty_bridge, "_WRITE_SHUTDOWN_GRACE", 0.05):
            task = asyncio.create_task(bridge.write(b"x"))
            await asyncio.sleep(0.02)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
        assert proc.terminated.is_set()
        assert bridge._closed is True

    @pytest.mark.asyncio
    async def test_leaked_write_worker_is_logged(self, caplog):
        """terminate() that fails to unblock pywinpty leaves a thread parked in
        the default executor; that must be observable, not swallowed."""
        class _StuckProc:
            pid = 1

            def __init__(self):
                self.release_write = threading.Event()

            def write(self, _text):
                self.release_write.wait(timeout=5.0)

            def terminate(self, force=False):
                pass  # does NOT release the write

        proc = _StuckProc()
        bridge = WinPtyBridge(proc)
        with patch.object(win_pty_bridge, "_WRITE_SHUTDOWN_GRACE", 0.05), \
                caplog.at_level(logging.WARNING, logger="hermes_cli.win_pty_bridge"):
            assert await bridge.write(b"x", timeout=0.01) is False
        proc.release_write.set()
        assert any("thread leaked" in r.getMessage() for r in caplog.records)

    @pytest.mark.asyncio
    async def test_waiting_for_the_fence_does_not_count_against_the_write_deadline(self):
        """Other work holding the fence's profile lease is not a wedged ConPTY: a write that
        waits longer than the deadline to enter the fence still lands, and the shell survives."""
        proc = _HealthyProc()
        bridge = WinPtyBridge(proc)
        lease_free = threading.Event()
        waiting = threading.Event()

        def fence(write):
            waiting.set()
            lease_free.wait(timeout=5.0)
            return write()

        task = asyncio.create_task(bridge.write(b"keys", timeout=0.05, fence=fence))
        await async_wait_until(waiting.is_set)
        done, _ = await asyncio.wait({task}, timeout=0.3)
        assert not done
        lease_free.set()
        assert await task is True
        assert proc.written == ["keys"]
        assert not proc.terminated.is_set()

    @pytest.mark.asyncio
    async def test_a_fence_that_raises_propagates_and_keeps_conpty(self):
        """A lease that gives up is the fence refusing, not ConPTY wedging: what it raises
        reaches the caller, as on POSIX, and the shell stays up."""
        proc = _HealthyProc()
        bridge = WinPtyBridge(proc)

        def fence(_write):
            raise TimeoutError("profile lease busy")

        with pytest.raises(TimeoutError, match="profile lease busy"):
            await bridge.write(b"keys", fence=fence)
        assert proc.written == []
        assert not proc.terminated.is_set()
        assert bridge._closed is False

    @pytest.mark.asyncio
    async def test_a_write_wedged_inside_the_fence_terminates_conpty_and_frees_the_fence(self):
        """The deadline still bounds how long a wedged ConPTY can hold the fence."""
        class _WedgedProc:
            pid = 1

            def __init__(self):
                self.release_write = threading.Event()
                self.terminated = threading.Event()

            def write(self, _text):
                self.release_write.wait(timeout=5.0)

            def terminate(self, force=False):
                self.terminated.set()
                self.release_write.set()

        proc = _WedgedProc()
        bridge = WinPtyBridge(proc)
        lease = threading.Lock()

        def fence(write):
            with lease:
                return write()

        assert await bridge.write(b"x", timeout=0.05, fence=fence) is False
        assert proc.terminated.is_set()
        assert bridge._closed is True
        assert not lease.locked()

    @pytest.mark.asyncio
    async def test_a_write_cancelled_while_waiting_for_the_fence_lands_and_keeps_conpty(self):
        """A socket leaving while the lease is busy is not a stall: the keystrokes land once
        the lease frees, and the shell survives."""
        proc = _HealthyProc()
        bridge = WinPtyBridge(proc)
        lease_free = threading.Event()
        waiting = threading.Event()

        def fence(write):
            waiting.set()
            lease_free.wait(timeout=5.0)
            return write()

        with patch.object(win_pty_bridge, "_WRITE_SHUTDOWN_GRACE", 0.05):
            task = asyncio.create_task(bridge.write(b"keys", timeout=0.05, fence=fence))
            await async_wait_until(waiting.is_set)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert not proc.terminated.is_set()
            lease_free.set()
            await async_wait_until(lambda: proc.written == ["keys"] and not bridge._late_writes)
        assert not proc.terminated.is_set()
        assert bridge._closed is False

    @pytest.mark.asyncio
    async def test_idle_terminals_leave_the_default_executor_free(self):
        """Every terminal's drain reads in the default executor, which also runs
        keystrokes, admission and cleanup. An idle shell's read must return on its
        timeout, or a few quiet terminals hold every worker until one prints."""
        from concurrent.futures import ThreadPoolExecutor
        import socket

        from hermes_cli.pty_session import PtySession

        class _IdleShell:
            """pywinpty 3.0.5's PtyProcess: a reader thread copies ConPTY output to a
            loopback socket, ``read`` is a blocking recv on it, ``fileno`` exposes it."""
            pid = 1

            def __init__(self):
                self.output, self.console = socket.socketpair()
                self.polled = threading.Event()

            def fileno(self):
                self.polled.set()  # the bridge's bounded select asks for it on every poll
                return self.output.fileno()

            def read(self, size):
                data = self.output.recv(size)
                if not data:
                    raise EOFError("Pty is closed")
                return data.decode("utf-8")

            def isalive(self):
                return True

            def terminate(self, force=False):
                self.console.close()

        loop = asyncio.get_running_loop()
        loop.set_default_executor(ThreadPoolExecutor(max_workers=2))
        shells = [_IdleShell() for _ in range(4)]
        sessions = [PtySession(f"terminal-{n}", WinPtyBridge(shell), buffer_cap=64, read_timeout=0.05)
                    for n, shell in enumerate(shells)]
        try:
            for session in sessions:
                await session.start()
            # Every idle shell's reader has polled it; unbounded reads on the two-worker
            # default pool would hold both workers and leave two shells never polled.
            await async_wait_until(lambda: all(shell.polled.is_set() for shell in shells), timeout=3)
            assert await asyncio.wait_for(asyncio.to_thread(lambda: "ran"), 3) == "ran"
            shells[1].console.sendall("héllo".encode())
            await async_wait_until(lambda: sessions[1].buffer.snapshot() == "héllo".encode(), timeout=3)
        finally:
            for shell in shells:
                shell.terminate()
            for session in sessions:
                await session.close()

    @pytest.mark.platforms("posix")  # non-Windows only
    def test_spawn_raises_unavailable_off_windows(self):
        with pytest.raises(PtyUnavailableError):
            WinPtyBridge.spawn(["true"])
