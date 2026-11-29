"""A real read whose progress source can outlive the tool dispatch."""

import os
import time
from pathlib import Path
from types import SimpleNamespace

from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway._turn_host_parity_support import TIMEOUT
from tests.tui_gateway.test_rust_tool_bridge_real_write import install_surface as install_file_tools
from tests.waiting import wait_until

APPROVAL_TIME = 1_800_000_000


def install_surface() -> None:
    from agent import tool_executor
    from agent.tool_progress_relay import current_tool_progress
    from tools import approval_gateway_wait
    from tools.registry import registry

    install_file_tools()
    approval_gateway_wait.time = SimpleNamespace(time=lambda: APPROVAL_TIME, monotonic=time.monotonic)
    dispatch = registry.dispatch
    complete = tool_executor._emit_tool_complete_and_risk
    reporters = {}
    home = Path.home()

    def progressive_read(name, args, **kwargs):
        result = dispatch(name, args, **kwargs)
        if name == "read_file":
            report = current_tool_progress()
            assert report is not None
            reporters["read_file"] = report
            report(1, 2, "First page")
            (home / "read-started").touch()
            wait_until((home / "release-read").is_file, timeout=TIMEOUT, what="client released read")
            report(2, 2, "Last page")
            (home / "read-returned").touch()
        return result

    def after_complete(agent, ref, *args, **kwargs):
        complete(agent, ref, *args, **kwargs)
        if ref.name == "read_file" and os.environ["PUBLIC_TOOL_CASE"] != "interrupt":
            # A final update bypasses progress throttling. The round is still live here.
            reporters.pop(ref.name)(2, 2, "Stale page")
            (home / "late-report-attempted").touch()

    registry.dispatch = progressive_read
    tool_executor._emit_tool_complete_and_risk = after_complete


if __name__ == "__main__":
    dashboard._serve()
