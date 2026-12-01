"""#99692 sibling wire — the host compression deadline must stop EVERY aux
stream consumer, not only the chat.completions accumulator.

``aux_stream_deadline`` (salvaged from PR #99779 by @JoaoMarcos44) publishes
the ``CompressionCommitFence`` ceiling to the streamed chat.completions path.
The Anthropic Messages adapter consumes its stream internally, and its
``on_stream_event`` hook only ticked progress and never stopped the stream at
all (nor honoured a hard cancel).

It now stops at the host's absolute deadline, so an abandoned summary is not
billed to completion on a socket nobody is waiting for.
"""

from __future__ import annotations

import time
from types import SimpleNamespace
from unittest.mock import patch

import pytest

from agent import auxiliary_client as aux
from agent.anthropic_adapter import create_anthropic_message


# ── Anthropic Messages wire ──────────────────────────────────────────────


class _AnthropicStream:
    def __init__(self, count=10_000, delay=0.01):
        self._count, self._delay = count, delay
        self.yielded = 0
        self.exited = False
        self.response = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.exited = True
        return False

    def __iter__(self):
        for _ in range(self._count):
            time.sleep(self._delay)
            self.yielded += 1
            yield SimpleNamespace(
                type="content_block_delta", delta=SimpleNamespace(text="tok"),
            )
        yield SimpleNamespace(type="message_stop")

    def get_final_message(self):
        return SimpleNamespace(content=[SimpleNamespace(type="text", text="summary")])


def _anthropic_client(stream):
    return SimpleNamespace(
        messages=SimpleNamespace(
            stream=lambda **_kw: stream,
            create=lambda **_kw: pytest.fail("must not fall back to create()"),
        )
    )


def test_anthropic_stream_stops_at_the_host_deadline():
    stream = _AnthropicStream()
    ticks = []
    with (
        aux.aux_progress_hook(lambda: ticks.append(1)),
        aux.aux_stream_deadline(time.monotonic() + 0.3),
    ):
        hook = aux._anthropic_aux_stream_event_hook()
        start = time.monotonic()
        with pytest.raises(TimeoutError, match="timed out at the host compression deadline"):
            create_anthropic_message(
                _anthropic_client(stream), {"model": "m", "messages": []},
                on_stream_event=hook,
            )
    assert time.monotonic() - start < 5.0
    assert stream.exited, "stream context must be closed on the deadline"
    assert ticks, "substantive deltas must still tick the progress hook"
    assert stream.yielded < 1000


def test_anthropic_stream_honours_an_explicit_hard_cancel():
    stream = _AnthropicStream()
    cancelled = {"v": False}
    with (
        aux.aux_progress_hook(lambda: None),
        aux.aux_interrupt_protection(cancel_check=lambda: cancelled["v"]),
    ):
        hook = aux._anthropic_aux_stream_event_hook()

        def _flip_after_first(event, _inner=hook):
            cancelled["v"] = True
            _inner(event)

        with pytest.raises(aux.AuxiliaryExplicitCancellation):
            create_anthropic_message(
                _anthropic_client(stream), {"model": "m", "messages": []},
                on_stream_event=_flip_after_first,
            )
    assert stream.yielded == 1
    assert stream.exited


def test_anthropic_stream_without_host_deadline_runs_to_completion():
    stream = _AnthropicStream(count=5, delay=0)
    with aux.aux_progress_hook(lambda: None):
        hook = aux._anthropic_aux_stream_event_hook()
        message = create_anthropic_message(
            _anthropic_client(stream), {"model": "m", "messages": []},
            on_stream_event=hook,
        )
    assert message.content[0].text == "summary"
    assert stream.yielded == 5
