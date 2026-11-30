"""The turn host benchmark keeps settlement and next-writable timings distinct (#964)."""

import pytest

from tests.tui_gateway._bridge_overhead import timings

OBSERVED_NS = dict(
    submit=1_000_000_000, first_event=1_010_000_000, tool_complete=1_040_000_000,
    public_terminal=1_100_000_000, idle_event=1_103_000_000, parent_idle_reply=1_108_000_000,
    next_submit=1_109_000_000, next_admission_reply=1_130_000_000,
)


def test_next_writable_is_measured_after_public_settlement():
    result = timings(OBSERVED_NS)

    assert result["next_writable_ms"] > result["public_settlement_ms"]
    assert result == {
        "first_event_ms": 10, "tool_complete_to_terminal_ms": 60, "turn_ms": 100,
        "public_settlement_ms": 100, "terminal_to_idle_event_ms": 3, "terminal_to_parent_idle_ms": 8,
        "settled_to_probe_send_ms": 1, "next_writable_ms": 130, "terminal_to_next_writable_ms": 30,
        "probe_ack_ms": 21,
    }


def test_collapsed_clock_is_rejected():
    collapsed = OBSERVED_NS | {"next_admission_reply": OBSERVED_NS["public_terminal"]}

    with pytest.raises(AssertionError, match="next writable must follow public settlement"):
        timings(collapsed)
