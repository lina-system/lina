"""Verify host ownership at the point preceding lease and turn.start."""

from contextlib import ExitStack
from itertools import combinations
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


@pytest.mark.parametrize("capabilities", [None, [], ["other"], "tool_bridge.v1", ["tool_bridge.v1"]])
def test_only_negotiated_bridge_obtains_durable_turn(turn, monkeypatch, capabilities):
    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    advertise(session["agent"], "search_files")
    monkeypatch.setattr(RustHostSupervisor, "start", lambda host: host._hello.update(capabilities=capabilities))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        selected = select_host(frame["sid"], session, CFG, frame, leases)
        rows = db.get_messages_as_conversation(frame["session_key"])
        if capabilities == ["tool_bridge.v1"]:
            assert isinstance(selected, RustHostSupervisor)
            assert frame["turn_plan"]["tool_bridge"] == "tool_bridge.v1"
            assert [row["role"] for row in rows] == ["user"]
        else:
            assert selected is sentinel.python
            assert "turn_plan" not in frame and not rows


@pytest.mark.parametrize("extra", [
    "terminal", "clarify", "todo", "memory", "session_search", "delegate_task",
    "execute_code", "tool_call", "tool_search", "mcp_example", "plugin_example", "computer", "image_generate",
])
def test_excluded_advertisement_selects_python_before_rust_start(turn, monkeypatch, extra):
    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    advertise(session["agent"], "search_files")
    advertise(session["agent"], extra)
    monkeypatch.setattr(RustHostSupervisor, "start", lambda host: pytest.fail("excluded Rust host started"))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel.python
    assert not db.get_messages_as_conversation(frame["session_key"])
    assert "turn_plan" not in frame


@pytest.mark.parametrize("names", [
    names for count in range(1, 5)
    for names in combinations(("read_file", "search_files", "write_file", "patch"), count)
])
def test_advertised_subset_with_matching_pin_obtains_durable_turn(turn, monkeypatch, names):
    session, frame, db = turn
    agent = session["agent"]
    session["transport"] = WSTransport(None, None)
    agent.tools.clear()
    agent.valid_tool_names.clear()
    for name in names:
        advertise(agent, name)
    # Legacy names and current schemas can coexist in a persisted pin.
    pin = [schema if index % 2 else name for index, (schema, name) in enumerate(zip(agent.tools, names))]
    db.update_session_tool_names(frame["session_key"], {"tools": pin})
    monkeypatch.setattr(RustHostSupervisor, "start",
                        lambda host: host._hello.update(capabilities=["tool_bridge.v1"]))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        selected = select_host(frame["sid"], session, CFG, frame, leases)
        assert isinstance(selected, RustHostSupervisor)
        plan = frame["turn_plan"]
        assert tuple(tool["function"]["name"] for tool in plan["tools"]) == names
        assert plan.get("tool_bridge") == (None if names == ("read_file",) else "tool_bridge.v1")
        assert [row["role"] for row in db.get_messages_as_conversation(frame["session_key"])] == ["user"]


@pytest.mark.parametrize("case", [
    "stdio", "image", "restored-pin", "different-valid-pin", "executor-inventory", "different-valid-executor",
])
def test_ineligible_text_session_leaves_transcript_untouched(turn, monkeypatch, case):
    session, frame, db = turn
    advertise(session["agent"], "search_files")
    if case != "stdio":
        session["transport"] = WSTransport(None, None)
    if case == "image":
        session["attached_images"] = ["synthetic.png"]
    elif case == "restored-pin":
        db.update_session_tool_names(frame["session_key"], ["read_file", "search_files", "terminal"])
    elif case == "different-valid-pin":
        db.update_session_tool_names(frame["session_key"], ["read_file", "patch"])
    elif case == "executor-inventory":
        session["agent"].valid_tool_names.add("terminal")
    elif case == "different-valid-executor":
        session["agent"].valid_tool_names.add("write_file")
    monkeypatch.setattr(RustHostSupervisor, "start", lambda host: pytest.fail("ineligible Rust host started"))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel.python
    assert not db.get_messages_as_conversation(frame["session_key"])


def test_between_turn_tool_refresh_routes_widened_session_to_python(turn, monkeypatch):
    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    advertise(session["agent"], "search_files")
    monkeypatch.setattr("agent.delegation_backends.apply_requested_tool_rebuild",
                        lambda agent: advertise(agent, "mcp_example"))
    monkeypatch.setattr(RustHostSupervisor, "start", lambda host: pytest.fail("widened tool set reached Rust"))
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel.python
    assert "mcp_example" in session["agent"].valid_tool_names
    assert not db.get_messages_as_conversation(frame["session_key"])
