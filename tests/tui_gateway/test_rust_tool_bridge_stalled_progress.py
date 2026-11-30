"""Public turn settlement while a tool progress write to the dashboard socket is stalled."""

from __future__ import annotations

import sys
from pathlib import Path
from typing import Literal

import pytest

from tests.tui_gateway import _rust_tool_bridge_faults as faults
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Reply, loopback_model
from tests.tui_gateway.test_rust_tool_bridge_parity import script
from tests.tui_gateway.test_turn_host_parity import _host_pid
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
MODULE = __name__


def install_surface() -> None:
    """Hold the first public ``tool.progress`` write until the test releases it."""
    faults.install_surface()
    if MODULE not in sys.orig_argv:
        return

    from tui_gateway.ws import WSTransport

    home = Path.home()
    write = WSTransport.write

    def stalled_write(transport: WSTransport, obj: dict) -> bool:
        params = obj.get("params")
        if (isinstance(params, dict) and params.get("type") == "tool.progress"
                and not (home / "progress-write-entered").exists()):
            (home / "progress-write-entered").touch()
            wait_until((home / "release-progress").is_file, timeout=TIMEOUT, what="test released progress write")
        return write(transport, obj)

    WSTransport.write = stalled_write


@pytest.mark.parametrize("impl", ["python", "rust"])
@pytest.mark.parametrize("kill_child", [False, True], ids=["session-interrupt", "child-death"])
def test_turn_settles_while_progress_write_is_stalled(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, impl: Literal["python", "rust"], kill_child: bool,
) -> None:
    home = tmp_path / "home"
    monkeypatch.setattr(faults, "MODULE", MODULE)
    with loopback_model((Reply(calls=script("single_read")),)) as model:
        with faults.fault_dashboard(tmp_path, model, "blocked_read", impl=impl) as ws:
            try:
                faults.submit(ws, "Read the synthetic workspace.")
                pid = _host_pid(home, impl, faults.rust_binary())
                wait_until((home / "progress-write-entered").is_file, timeout=TIMEOUT,
                           what="public progress write entered its stall")
                offset = len(ws.events)
                # The Python parent relays the child's stream in order, so its
                # Stop terminal follows the stalled frame. The ack does not.
                in_order = impl == "python" and not kill_child
                faults.settle_within_budget(ws, child_pid=pid if kill_child else None,
                                            blocked="the progress write", terminal=not in_order)
                assert not (home / "read-returned").exists(), "The read must still be held at public settlement"
            finally:
                (home / "release-progress").touch()
                (home / "release").touch()

            if in_order:
                assert ws.finish(offset)["status"] == "interrupted"
            if impl == "rust" or not kill_child:
                wait_until((home / "read-returned").is_file, timeout=TIMEOUT, what="held read returned")
            ws.rpc("gateway.ping")
            late = [e["payload"].get("progress") for e in ws.events[offset:]
                    if e.get("session_id") == SID and e["type"] == "tool.progress"]
            # Only the write admitted before Stop may land; the read's second report must not.
            assert late in ([], [1.0]), f"Stopped read published progress: {late}"
        assert len(model.requests) == 1 and not model.errors


if __name__ == "__main__":
    faults.dashboard._serve()
