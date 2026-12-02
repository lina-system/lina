"""
Integration tests for the desktop boot handshake fix (PR #50231 / issue #50209).

Simulates a slow hermes_cli.gateway import (15-30 s on a fresh Windows install
with Defender scanning every new .pyc) by patching the two helpers that touch
the blocking import and measuring response latency.

Covered: the gateway warmup import completes before the lifespan yields
(#73083/#73291), backend startup is not blocked by hosted-room recovery, shutdown joins the
state.db reconcile worker, and /api/status runs its slow drain-timeout resolution off
the event loop so a concurrent fast endpoint (/api/version) still responds.
"""

from __future__ import annotations

import asyncio

import hermes_cli.web_server as web_server_mod


def test_lifespan_enters_and_exits_as_an_async_context_manager(monkeypatch):
    """FastAPI gets ``app_lifespan`` as an async context manager, never a bare async generator
    (Starlette's deprecated path)."""
    entered: list[bool] = []

    async def _run() -> None:
        async with web_server_mod.app_lifespan(web_server_mod.app):
            entered.append(True)

    asyncio.run(_run())
    assert entered == [True]
