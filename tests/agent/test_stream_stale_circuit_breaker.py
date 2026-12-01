"""Cross-turn stream-stale circuit breaker (issue #58962).

A session wedged against an unresponsive provider can hit the stale-stream
detector on every turn and loop forever, burning the full 180s×retries each
turn with no response (observed: 494 consecutive failures over 3+ days).

These tests cover the guard added to ``interruptible_streaming_api_call``:

- a session that has already tripped the consecutive-stale threshold short
  circuits immediately (no network attempt, no 180s wait) with a clear error;
- a successful stream resets the consecutive-stale streak;
- a stale-stream kill increments the consecutive-stale streak.

The harness drives the chat-completions stream through ``_StreamingCall._open_chat_stream``.
"""

import threading

import httpx
import pytest
from unittest.mock import MagicMock

from types import SimpleNamespace


def _make_agent(**kwargs):
    from run_agent import AIAgent

    defaults = dict(
        api_key="test-key",
        base_url="https://example.com/v1",
        model="test-model",
        quiet_mode=True,
        skip_context_files=True,
        skip_memory=True,
    )
    defaults.update(kwargs)
    agent = AIAgent(**defaults)
    agent.api_mode = "chat_completions"
    agent._create_request_openai_client = lambda *a, **k: MagicMock()
    agent._close_request_openai_client = lambda *a, **k: None
    return agent


class _ChatStream:
    """A raw provider stream (no ``choices``: a completed response would short-circuit)."""

    response = None

    def __init__(self, chunks):
        self._chunks = chunks

    def __iter__(self):
        return self._chunks

    def close(self):
        pass


def _serve(monkeypatch, chunks_factory):
    """Each attempt registers its request client (what a stale kill aborts) and its chat
    stream yields ``chunks_factory()``; returns the list of opened attempts."""
    from agent import chat_completion_helpers as h

    opened = []

    def _open(self, stream_kwargs):
        opened.append(1)
        self._attempt_request_client = self.clients.set_client(MagicMock())
        return _ChatStream(chunks_factory())

    monkeypatch.setattr(h._StreamingCall, "_open_chat_stream", _open)
    return opened


def _good_chunks():
    delta = SimpleNamespace(content="ok", tool_calls=None, reasoning_content=None, reasoning=None)
    yield SimpleNamespace(choices=[SimpleNamespace(index=0, delta=delta, finish_reason="stop")],
                          model="test-model", usage=None)


class TestStreamStaleCircuitBreaker:
    def test_interrupted_pre_response_wait_advances_streak(self, monkeypatch):
        """Qualified pre-response interrupts advance the breaker, while early
        and mid-stream user cancellations remain neutral."""
        from agent.chat_completion_helpers import (
            _check_stale_giveup,
            _record_interrupted_provider_wait,
        )

        monkeypatch.setenv("HERMES_STREAM_STALE_GIVEUP", "2")
        agent = _make_agent()
        agent._consecutive_stale_streams = 0

        assert _record_interrupted_provider_wait(agent, 29.9, response_started=False) is False
        assert _record_interrupted_provider_wait(agent, 45.0, response_started=True) is False
        assert agent._consecutive_stale_streams == 0

        assert _record_interrupted_provider_wait(agent, 45.0, response_started=False) is True
        assert agent._consecutive_stale_streams == 1

        assert _record_interrupted_provider_wait(agent, 60.0, response_started=False) is True
        with pytest.raises(RuntimeError, match="2 consecutive stale attempts"):
            _check_stale_giveup(agent)

    @pytest.mark.filterwarnings("ignore::pytest.PytestUnhandledThreadExceptionWarning")
    def test_short_circuits_when_streak_at_threshold(self, monkeypatch):
        """A session already past the consecutive-stale threshold must abort
        immediately without opening a stream or waiting out the stale timeout."""
        monkeypatch.setenv("HERMES_STREAM_STALE_GIVEUP", "3")

        agent = _make_agent()
        agent._consecutive_stale_streams = 3  # simulate prior wedged turns

        # The stream must never be opened on the short-circuit path.
        opened = _serve(monkeypatch, _good_chunks)
        with pytest.raises(RuntimeError, match="unresponsive"):
            agent._interruptible_streaming_api_call({})

        assert opened == []
        # The streak is NOT reset on the short-circuit so subsequent turns
        # keep failing fast instead of re-attempting forever.
        assert agent._consecutive_stale_streams == 3

    @pytest.mark.filterwarnings("ignore::pytest.PytestUnhandledThreadExceptionWarning")
    def test_success_resets_streak(self, monkeypatch):
        """A stream that completes successfully clears the consecutive-stale
        streak so a recovered provider resumes normally."""
        monkeypatch.setenv("HERMES_STREAM_STALE_GIVEUP", "3")

        agent = _make_agent()
        agent._consecutive_stale_streams = 2  # below the giveup=3 threshold
        _serve(monkeypatch, _good_chunks)

        resp = agent._interruptible_streaming_api_call({})
        assert resp is not None
        assert agent._consecutive_stale_streams == 0

    @pytest.mark.filterwarnings("ignore::pytest.PytestUnhandledThreadExceptionWarning")
    def test_stale_kill_increments_streak(self, monkeypatch):
        """Each stale-stream kill increments the consecutive-stale streak so a
        wedged session eventually trips the breaker."""
        monkeypatch.setenv("HERMES_STREAM_STALE_TIMEOUT", "0.1")
        monkeypatch.setenv("HERMES_STREAM_STALE_GIVEUP", "50")

        agent = _make_agent()
        agent._consecutive_stale_streams = 0
        unblock = threading.Event()

        def _blocking_gen():
            unblock.wait(timeout=5.0)
            raise httpx.ConnectError("connection dropped after close()")
            yield  # make this a generator so next() triggers the wait

        # Every attempt blocks, trips the stale detector, and fails.
        _serve(monkeypatch, _blocking_gen)
        # #67142: the stale detector aborts the request-local client's sockets from the
        # poll thread, so unblock on the abort to simulate the socket shutdown waking the read.
        agent._abort_request_openai_client = lambda *a, **k: unblock.set()

        with pytest.raises(Exception):
            agent._interruptible_streaming_api_call({})

        # At least one stale kill happened; the streak must have advanced.
        assert agent._consecutive_stale_streams >= 1

    @pytest.mark.filterwarnings("ignore::pytest.PytestUnhandledThreadExceptionWarning")
    @pytest.mark.parametrize("slow", ["worker_start", "worker_unwind"])
    def test_one_attempt_counts_once_however_often_the_timer_fires(self, monkeypatch, caplog, slow):
        """The stale timer re-fires every window while the worker has not started its
        attempt yet (CPU-starved host) or has not unwound a kill; one attempt must still
        count once, or a single wedged turn trips the breaker for the next one."""
        from agent import chat_completion_helpers as h

        monkeypatch.setenv("HERMES_STREAM_STALE_TIMEOUT", "0.1")
        monkeypatch.setenv("HERMES_STREAM_STALE_GIVEUP", "50")
        monkeypatch.setenv("HERMES_STREAM_RETRIES", "0")
        agent = _make_agent()
        agent._consecutive_stale_streams = 0
        unblock = threading.Event()

        if slow == "worker_start":
            start = h._StreamingCall._start_stream_attempt

            def _late_start(self):
                threading.Event().wait(1.0)
                return start(self)

            monkeypatch.setattr(h._StreamingCall, "_start_stream_attempt", _late_start)
            agent._abort_request_openai_client = lambda *a, **k: unblock.set()
        else:
            agent._abort_request_openai_client = lambda *a, **k: None  # the kill never wakes the read

        def _blocking_gen():
            unblock.wait(timeout=1.2)
            raise httpx.ConnectError("connection dropped")
            yield

        _serve(monkeypatch, _blocking_gen)
        with caplog.at_level("WARNING", logger="agent.chat_completion_helpers"), pytest.raises(Exception):
            agent._interruptible_streaming_api_call({})

        kills = sum("Stream stale for" in r.getMessage() for r in caplog.records)
        assert kills >= 2, f"scenario needs the timer to re-fire; saw {kills} kill(s)"
        assert agent._consecutive_stale_streams == 1
