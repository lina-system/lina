"""Verify host ownership at the point preceding lease and turn.start.

Excluded-capability routing is covered end-to-end by
``test_rust_tool_bridge_parity.py::test_excluded_capability_uses_python_before_turn_start``.
"""

from contextlib import ExitStack
import json
import os
import sys
from unittest.mock import sentinel

import pytest

from tests.tui_gateway.test_rust_turn_plan import turn
from tui_gateway import server
from tui_gateway.rust_host_supervisor import RustHostSupervisor, select_host
from tui_gateway.ws import WSTransport

__all__ = ["turn"]
pytestmark = [pytest.mark.platforms("linux"), pytest.mark.usefixtures("real_build_revision")]

CFG = {"compute_host_impl": "rust", "compute_host_heartbeat_secs": 15, "compute_host_respawn_max": 0}


def advertise(agent, name):
    agent.tools.append({"type": "function", "function": {"name": name, "parameters": {"type": "object"}}})
    agent.valid_tool_names.add(name)


def _install_stub_host(tmp_path, monkeypatch, revision, *, capabilities=None, marker=None):
    bin_dir = tmp_path / "stub-bin"
    bin_dir.mkdir(exist_ok=True)
    host_bin = bin_dir / "lina-turn-host"
    hello = {"type": "hello", "host_pid": 0, "boot_id": "stub", "build_sha": revision,
             "cwd": str(tmp_path), "hermes_home": "", "capabilities": capabilities}
    script = (
        f"#!{sys.executable}\n"
        "import json, os, pathlib, sys\n"
        f"marker = {str(marker)!r}\n"
        "if marker != 'None':\n"
        "    pathlib.Path(marker).write_text('started', encoding='utf-8')\n"
        f"hello = {json.dumps(hello)}\n"
        "hello['host_pid'] = os.getpid()\n"
        "hello['hermes_home'] = os.environ.get('HERMES_HOME', '')\n"
        "sys.stdout.write(json.dumps(hello) + '\\n')\n"
        "sys.stdout.flush()\n"
        "for line in sys.stdin:\n"
        "    frame = json.loads(line)\n"
        "    if frame.get('type') == 'shutdown':\n"
        "        sys.stdout.write(json.dumps({'type': 'shutdown.ack', 'request_id': frame.get('request_id')}) + '\\n')\n"
        "        sys.stdout.flush()\n"
        "        break\n"
    )
    host_bin.write_text(script, encoding="utf-8")
    host_bin.chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}")


@pytest.mark.parametrize("capabilities", [None, [], ["other"], "tool_bridge.v1", ["tool_bridge.v1"]])
def test_only_negotiated_bridge_obtains_durable_turn(turn, tmp_path, monkeypatch, real_build_revision, capabilities):
    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    advertise(session["agent"], "search_files")
    _install_stub_host(tmp_path, monkeypatch, real_build_revision, capabilities=capabilities)
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        selected = select_host(frame["sid"], session, CFG, frame, leases)
        try:
            rows = db.get_messages_as_conversation(frame["session_key"])
            if capabilities == ["tool_bridge.v1"]:
                assert isinstance(selected, RustHostSupervisor)
                assert frame["turn_plan"]["tool_bridge"] == "tool_bridge.v1"
                assert [row["role"] for row in rows] == ["user"]
            else:
                assert selected is sentinel.python
                assert "turn_plan" not in frame and not rows
        finally:
            if isinstance(selected, RustHostSupervisor):
                selected.shutdown()


@pytest.mark.parametrize("case", ["stdio", "image", "restored-pin", "executor-inventory"])
def test_ineligible_text_session_leaves_transcript_untouched(turn, tmp_path, monkeypatch, real_build_revision, case):
    session, frame, db = turn
    advertise(session["agent"], "search_files")
    if case != "stdio":
        session["transport"] = WSTransport(None, None)
    if case == "image":
        session["attached_images"] = ["synthetic.png"]
    elif case == "restored-pin":
        db.update_session_tool_names(frame["session_key"], ["read_file", "search_files", "terminal"])
    elif case == "executor-inventory":
        session["agent"].valid_tool_names.add("terminal")
    marker = tmp_path / "started.flag"
    _install_stub_host(tmp_path, monkeypatch, real_build_revision, capabilities=["tool_bridge.v1"], marker=marker)
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel.python
    assert not marker.exists()
    assert not db.get_messages_as_conversation(frame["session_key"])


def test_between_turn_tool_refresh_routes_widened_session_to_python(turn, tmp_path, monkeypatch, real_build_revision):
    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    advertise(session["agent"], "search_files")
    marker = tmp_path / "started.flag"
    _install_stub_host(tmp_path, monkeypatch, real_build_revision, capabilities=["tool_bridge.v1"], marker=marker)
    monkeypatch.setattr("agent.delegation_backends.apply_requested_tool_rebuild",
                        lambda agent: advertise(agent, "mcp_example"))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel.python
    assert not marker.exists()
    assert "mcp_example" in session["agent"].valid_tool_names
    assert not db.get_messages_as_conversation(frame["session_key"])
