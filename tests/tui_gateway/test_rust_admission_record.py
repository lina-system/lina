"""The local admission record describes the final pre-start host selection."""

import logging
from contextlib import ExitStack
from unittest.mock import sentinel

import pytest

from tests.tui_gateway.test_rust_host_bridge_admission import CFG, advertise
from tests.tui_gateway.test_rust_turn_plan import turn
from tui_gateway import rust_host_supervisor, server
from tui_gateway.host_supervisor import NativeHostBuildError
from tui_gateway.rust_host_supervisor import RustHostSupervisor, select_host
from tui_gateway.ws import WSTransport

__all__ = ["turn"]
pytestmark = pytest.mark.platforms("linux")


@pytest.mark.parametrize(("scenario", "reason"), [
    ("native", "native"),
    ("bridge", "bridged"),
    ("old_hello", "missing_capability"),
    ("build_mismatch", "build_mismatch"),
    ("unknown_parent", "build_unknown"),
    ("tool", "unsupported_tool"),
    ("voice", "voice_turn"),
    ("pin", "tool_pin_mismatch"),
    ("image", "unsupported_input"),
    ("python", None),
    ("default_python", None),
    ("python_hook", "python_hook"),
    ("python_middleware", "python_middleware"),
    ("fallback_chain", "fallback_chain"),
    ("bot_mode", "bot_mode"),
    ("compression_policy", "compression_policy"),
    ("context_pressure", "context_pressure"),
])
def test_record_matches_host_and_durable_admission(turn, monkeypatch, caplog, scenario, reason):
    session, frame, db = turn
    frame["text"] = "Private synthetic prompt"
    session["transport"] = WSTransport(None, None)
    if scenario not in {"native", "python"}:
        advertise(session["agent"], "search_files")
    if scenario == "bridge":
        advertise(session["agent"], "write_file")
        advertise(session["agent"], "patch")
    if scenario == "tool":
        advertise(session["agent"], "private_dynamic_tool")
    elif scenario == "voice":
        session["voice_turn"] = True
    elif scenario == "pin":
        db.update_session_tool_names(frame["session_key"], ["read_file"])
    elif scenario == "image":
        frame["attached_images"] = ["/private/synthetic.png"]
    elif scenario == "python_hook":
        monkeypatch.setattr("hermes_cli.plugins.has_hook", lambda name: name == "pre_tool_call")
    elif scenario == "python_middleware":
        monkeypatch.setattr("hermes_cli.plugins.has_middleware", lambda name: name == "tool_request")
    elif scenario == "fallback_chain":
        session["agent"]._fallback_chain = [{"model": "private-synthetic-model"}]
    elif scenario == "bot_mode":
        advertise(session["agent"], "setup_beat")
    elif scenario == "compression_policy":
        monkeypatch.setattr(session["agent"], "context_compressor", sentinel.custom_compressor)
    elif scenario == "context_pressure":
        monkeypatch.setattr(session["agent"].context_compressor, "should_compress", lambda tokens: True)

    def hello(host):
        if scenario == "build_mismatch":
            raise NativeHostBuildError("private synthetic hello")
        host._hello.update(capabilities=[] if scenario == "old_hello" else ["tool_bridge.v1"])

    monkeypatch.setattr(RustHostSupervisor, "start", hello)
    monkeypatch.setattr(rust_host_supervisor, "_build_sha",
                        lambda: "unknown" if scenario == "unknown_parent" else "a" * 40)
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel.python)
    cfg = {**CFG, "compute_host_impl": "python" if scenario == "python" else "rust"}
    if scenario == "default_python":
        del cfg["compute_host_impl"]
    with ExitStack() as leases, caplog.at_level(logging.INFO, logger=rust_host_supervisor.__name__):
        host = select_host(frame["sid"], session, cfg, frame, leases)
        if scenario in {"native", "bridge"}:
            assert isinstance(host, RustHostSupervisor)
            assert bool(frame["turn_plan"].get("tool_bridge")) == (scenario == "bridge")
            if scenario == "bridge":
                assert {tool["function"]["name"] for tool in frame["turn_plan"]["tools"]} == {
                    "read_file", "search_files", "write_file", "patch",
                }
            assert [row["role"] for row in db.get_messages_as_conversation(frame["session_key"])] == ["user"]
        else:
            assert host is sentinel.python
            assert "turn_plan" not in frame
            assert not db.get_messages_as_conversation(frame["session_key"])
    records = [r for r in caplog.records if r.getMessage().startswith("rust_admission ")]
    assert [r.getMessage() for r in records] == ([f"rust_admission reason={reason}"] if reason else [])
    assert all(r.exc_info is None and r.stack_info is None for r in records)


@pytest.mark.parametrize("failure", ["plan", "start", "lease"])
def test_unexpected_selection_failure_records_selection_error_and_rejects_turn(turn, monkeypatch, caplog, failure):
    from tui_gateway import rust_turn_plan

    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    secret = "private synthetic selection failure"

    def fail(*_args, **_kwargs):
        raise RuntimeError(secret)

    if failure == "plan":
        monkeypatch.setattr(rust_turn_plan, "plan_rust_admission", fail)
    elif failure == "lease":
        monkeypatch.setattr(rust_turn_plan, "rust_turn_lease", fail)
    monkeypatch.setattr(RustHostSupervisor, "start", fail if failure == "start" else (
        lambda host: host._hello.update(capabilities=["tool_bridge.v1"])))
    monkeypatch.setattr(RustHostSupervisor, "submit_turn",
                        lambda *_a, **_k: pytest.fail("a failed selection submitted a Rust turn"))
    monkeypatch.setattr(rust_host_supervisor, "_build_sha", lambda: "a" * 40)
    monkeypatch.setattr(server, "_get_compute_host_supervisor",
                        lambda cfg: pytest.fail("a failed selection fell back to Python"))
    monkeypatch.setattr(server, "_load_dashboard_process_isolation_config",
                        lambda: {**CFG, "turn_isolation": True})

    with caplog.at_level(logging.INFO):
        result = server._submit_prompt_to_compute_host("rpc", frame["sid"], session, "Private synthetic prompt")

    assert result["error"]["code"] == 5019
    assert "_compute_host_turn_id" not in session and not session.get("_compute_host_active")
    assert not db.get_messages_as_conversation(frame["session_key"])
    records = [r for r in caplog.records if r.getMessage().startswith("rust_admission ")]
    assert [(r.levelno, r.getMessage()) for r in records] == [(logging.WARNING, "rust_admission reason=selection_error")]
    assert all(r.exc_info is None and r.stack_info is None for r in records)
    assert not any(secret in r.getMessage() for r in caplog.records)
