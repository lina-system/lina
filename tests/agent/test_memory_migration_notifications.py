"""A startup warning is shown to the user, never only logged: a gateway-hosted agent (callbacks wired
per turn) replays it on its first turn."""
from agent.status_output import StatusOutputMixin


class StartupAgent(StatusOutputMixin):
    enabled_toolsets = disabled_toolsets = tools = []
    valid_tool_names = set()
    log_prefix = ""
    quiet_mode = False
    status_callback = notice_callback = tool_progress_callback = None

    def __init__(self, platform):
        self.platform = platform
        self.printed = []

    def _vprint(self, message, **kwargs):
        self.printed.append(message)


def test_a_gateway_hosted_cli_session_prints_the_startup_warning_on_its_first_turn():
    """``hermes chat`` runs its agent in the gateway: built before the viewer's print sink is wired, a
    startup line printed during init reached only the gateway's stdout log. It prints on the first turn, once."""
    agent = StartupAgent("cli")
    agent._gateway_session_key = "agent:main:cli:dm:local"
    agent._warning_presentation_enabled = lambda: True
    agent._emit_startup_warning("✓ Something moved out of core — installed its plugin.")
    assert agent.printed == []
    agent._replay_startup_warnings()  # first turn: the viewer's sink is wired now
    agent._replay_startup_warnings()
    assert agent.printed == ["✓ Something moved out of core — installed its plugin."]
