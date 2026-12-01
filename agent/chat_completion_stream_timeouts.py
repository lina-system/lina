"""Stream timeout policy for one chat_completions / anthropic_messages request.

Public seam shared by the Python streaming call and the Rust turn host, which
recomputes the read timeout per model request from ``stream_read_limits``.
"""

from __future__ import annotations

import logging

from agent.model_metadata import is_local_endpoint
from hermes_cli.timeouts import get_provider_request_timeout
from utils import env_float

logger = logging.getLogger(__name__)


def stream_stale_timeout(agent, api_kwargs: dict, est_tokens: int | None = None) -> float:
    """Stale-stream patience. Local endpoints (unless the env is set) get long but
    FINITE patience — 900s / ``agent.local_stream_stale_timeout`` /
    HERMES_LOCAL_STREAM_STALE_TIMEOUT — an infinite one stalled sessions on a
    crashed endpoint forever. Cloud values scale with context size and are
    floored for known reasoning models (else BrokenPipeError from the gateway).
    ``est_tokens`` replaces the context estimate of ``api_kwargs``."""
    from agent.chat_completion_helpers import (
        _cloud_stale_timeout_for,
        _configured_stale_base,
        _local_stream_stale_timeout_default,
    )

    base = _configured_stale_base(agent)
    if base == 180.0 and agent.base_url and is_local_endpoint(agent.base_url):
        stale = _local_stream_stale_timeout_default()
        logger.debug("Local provider detected (%s) — stale stream timeout set to %.0fs", agent.base_url, stale)
        return stale
    return _cloud_stale_timeout_for(agent, api_kwargs, est_tokens)


def stream_socket_timeouts(agent, stale: float | None) -> tuple[float, float, float]:
    """``(write, read, connect/pool)`` socket timeouts. Per-provider
    ``request_timeout_seconds`` wins over HERMES_API_TIMEOUT (1800s) and
    HERMES_STREAM_READ_TIMEOUT (120s); connect/pool cover the handshake, not
    inference: 30s, or capped at 60s when configured."""
    cfg = get_provider_request_timeout(agent.provider, agent.model)
    base = cfg if cfg is not None else env_float("HERMES_API_TIMEOUT", 1800.0)
    if cfg is not None:
        return base, cfg, min(base, 60.0)
    read = env_float("HERMES_STREAM_READ_TIMEOUT", 120.0)
    if read == 120.0 and agent.base_url and is_local_endpoint(agent.base_url):
        read = base  # local providers prefill for minutes
        logger.debug("Local provider detected (%s) — stream read timeout raised to %.0fs", agent.base_url, read)
    elif read == 120.0 and stale is not None and stale != float("inf") and stale > read:
        # Reasoning models pause mid-stream for minutes; the stale detector
        # tolerates that, so the raw read timeout must not fire first.
        read = stale
        logger.debug("Cloud reasoning stream — read timeout raised to %.0fs to match stale-stream detector", read)
    return base, read, 30.0


def stream_read_limits(agent, api_kwargs: dict) -> list[tuple[int, float]]:
    """``(min_context_tokens, read_seconds)`` per context tier of the stale policy,
    ascending from 0: the read timeout a request gets once its context estimate
    reaches ``min_context_tokens``."""
    from agent.chat_completion_helpers import _STALE_CONTEXT_FLOORS

    starts = (0, *(above + 1 for above, _ in reversed(_STALE_CONTEXT_FLOORS)))
    return [
        (start, stream_socket_timeouts(agent, stream_stale_timeout(agent, api_kwargs, start))[1])
        for start in starts
    ]
