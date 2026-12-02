"""Dashboard Hermes Console websocket tests."""

from __future__ import annotations


def test_interrupt_scope_cancels_agents_that_start_after_the_cancel():
    """A turn that begins after the host cancelled must be interrupted on entry, else a cancel racing
    agent construction leaves a live request behind."""
    from agent.interrupt_scope import InterruptScope, bind_interrupt_scope, track_in_interrupt_scope

    class Agent:
        def __init__(self):
            self.stops = []

        def hard_interrupt(self, message=None, *, tool_reason=None):
            self.stops.append(message)

    scope = InterruptScope()
    early, late_agent, unscoped = Agent(), Agent(), Agent()
    with bind_interrupt_scope(scope):
        with track_in_interrupt_scope(early):
            scope.cancel("Console command cancelled")
            with track_in_interrupt_scope(late_agent):
                pass
    with track_in_interrupt_scope(unscoped):  # no scope bound: nothing to register with
        scope.cancel("Console command cancelled")
    assert early.stops == ["Console command cancelled"]
    assert late_agent.stops == ["Console command cancelled"]
    assert unscoped.stops == []
