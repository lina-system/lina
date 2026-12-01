"""Timestamp rendering must not discard the exact sent user-message prefix."""

from datetime import datetime
from zoneinfo import ZoneInfo

import pytest

from gateway.message_timestamps import render_user_content_with_timestamp
from gateway.run import _build_gateway_agent_history


STAMP = datetime(2026, 8, 20, 12, 0, tzinfo=ZoneInfo("UTC")).timestamp()
POLICY = "## Recall policy\nUse the retrieval tool when earlier details are needed."
NOTE = "[System note: Your previous turn was interrupted. Continue the old task.]"


def _render(text, timestamp=STAMP):
    from hermes_time import get_timezone

    return render_user_content_with_timestamp(text, timestamp, tz=get_timezone())



@pytest.mark.parametrize("timestamps", [False, True])
@pytest.mark.parametrize("embedded", [False, True])
@pytest.mark.parametrize("real_text", ["", "please check the result"])
def test_recovery_cleanup_never_restores_a_sidecar(timestamps, embedded, real_text):
    original = NOTE + (" " + real_text if real_text else "")
    if embedded:
        original = "[2026-08-20T12:00:00+00:00] " + original
    replay, _ = _build_gateway_agent_history(
        [{"role": "user", "content": original, "api_content": original + "\n\n" + POLICY, "timestamp": STAMP + 100}],
        inject_timestamps=timestamps,
    )
    if not real_text:
        assert replay == []
    else:
        assert "api_content" not in replay[0]
        assert "System note:" not in replay[0]["content"]
        expected_timestamp = STAMP if embedded else STAMP + 100
        assert replay[0]["content"] == (_render(real_text, expected_timestamp) if timestamps else real_text)
