"""Real protected file edits through the dashboard WebSocket after bridge admission."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Final, Literal

import pytest

from hermes_state_store import TEXT_CACHE, StoreUnavailableError
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _rust_tool_bridge_ws as harness
from tests.tui_gateway._parity_network_guard import build_network_guard, guarded_arm
from tests.tui_gateway._turn_host_parity_support import SESSION_KEY, SID, TIMEOUT, Json, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_rust_tool_bridge_approval_parity import _approval_config, _respond
from tests.tui_gateway.test_rust_tool_bridge_parity import ANSWER, binary, check_events, same
from tests.tui_gateway.test_turn_host_parity import _host_pid, _validate_row_identity

pytestmark = pytest.mark.platforms("linux")
WRITE_TOOLS: Final = ("write_file", "patch")
TARGET: Final = "AGENTS.md"
BEFORE: Final = "Synthetic original line.\n"
AFTER: Final = "Synthetic approved replacement.\n"


def install_surface() -> None:
    """Advertise registered tools and observe the real approval and atomic-write boundaries."""
    from tools import approval_gateway_wait
    from tools.file_operations import ShellFileOperations
    from tools.file_operations_common import ExecuteResult

    harness.ADMITTED = (*harness.ADMITTED, *WRITE_TOOLS)
    harness.install_surface()
    wait = approval_gateway_wait._await_gateway_decision
    atomic_write = ShellFileOperations._atomic_write

    def observe_wait(session_key, notify_cb, approval_data, *, surface="gateway"):
        decision = wait(session_key, notify_cb, approval_data, surface=surface)
        if approval_data.get("pattern_key") == "protected_instruction_file":
            harness._record("write_approval", session=session_key, resolved=decision["resolved"],
                            choice=decision["choice"])
        return decision

    def observe_write(file_ops: ShellFileOperations, path: str, content: str) -> ExecuteResult:
        result = atomic_write(file_ops, path, content)
        if Path(path).name == TARGET and result.exit_code == 0:
            harness._record("write_effect")
        return result

    approval_gateway_wait._await_gateway_decision = observe_wait
    ShellFileOperations._atomic_write = observe_write


@pytest.fixture
def write_sandbox(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path, str]:
    monkeypatch.setattr(harness, "MODULE", __name__)
    try:
        dsn = PROCESS_STORE.app_dsn()
    except StoreUnavailableError:
        PROCESS_STORE.refused_this_test = False
        pytest.fail("Disposable pgvector store required for real-write parity", pytrace=False)
    return tmp_path, build_network_guard(tmp_path), dsn


@pytest.mark.parametrize(("name", "legacy_rpc"), [
    ("write_file", False), ("patch", False), ("patch", True),
])
def test_ws_approved_real_write_matches_python(
    name: Literal["write_file", "patch"],
    legacy_rpc: bool,
    binary: Path,
    write_sandbox: tuple[Path, Path, str],
) -> None:
    root, guard, dsn = write_sandbox
    workspace = root / "workspace"
    target = workspace / TARGET
    creates_file = name == "write_file"
    args = (
        {"path": TARGET, "content": AFTER}
        if creates_file
        else {"mode": "replace", "path": TARGET, "old_string": BEFORE, "new_string": AFTER}
    )
    call_id = f"call_{name}"
    call: Json = {
        "id": call_id, "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }
    observed = {}
    for impl in ("python", "rust"):
        rust = impl == "rust"
        home = root / impl
        home.mkdir()
        workspace.mkdir()
        if not creates_file:
            target.write_text(BEFORE, encoding="utf-8")
        with loopback_model((Reply(calls=(call,)), Reply(text=ANSWER))) as model:
            _approval_config(home, workspace, model, impl, TIMEOUT)
            with guarded_arm(guard, home, {}) as env, harness.dashboard_ws(home, binary, dsn, env) as ws:
                ws.rpc("client.capabilities", server_requests=True)
                created = ws.rpc("session.create", cwd=str(workspace), messages=[])
                same((created["session_id"], created["stored_session_id"]), (SID, SESSION_KEY), f"{impl} session")
                submitted = ws.rpc("prompt.submit", session_id=SID, text="Apply the synthetic file edit.")
                same(submitted.get("turn_isolation"), True, f"{impl} isolated submit")
                host_pid = _host_pid(home, impl, binary)
                request = ws._until(lambda frame: frame.get("method") == "approval")
                params = request["params"]
                same((params["session_id"], params["pattern_key"], params["choices"]),
                     (SID, "protected_instruction_file", ["once", "deny"]), f"{impl} protected approval")
                same(TARGET in params["command"], True, f"{impl} approval target")
                same(target.read_bytes() if target.exists() else None,
                     None if creates_file else BEFORE.encode(), f"{impl} disk before consent")
                same(len(model.requests), 1, f"{impl} model waits for consent")
                if rust and legacy_rpc:
                    response = ws.rpc("approval.respond", session_id=SID,
                                      request_id=params["request_id"], choice="once")
                    same(response["resolved"], 1, f"{impl} matched approval waiter")
                else:
                    _respond(ws, request, "once")
                finished = ws.finish()
                same((finished["status"], finished["text"]), ("complete", ANSWER), f"{impl} terminal event")
                ws.rpc("gateway.ping")  # Drain already queued tool events.

            same(model.errors, [], f"{impl} model errors")
            same(len(model.requests), 2, f"{impl} model request count")
            schemas = model.requests[0]["tools"]
            same(sorted(schema["function"]["name"] for schema in schemas),
                 sorted((*harness.ADMITTED, *WRITE_TOOLS)), f"{impl} real schemas")
            assistant, result = model.requests[1]["messages"][-2:]
            staged, = assistant["tool_calls"]
            same((assistant["role"], staged["id"], staged["type"], staged["function"]["name"],
                  json.loads(staged["function"]["arguments"])),
                 ("assistant", call_id, "function", name, args), f"{impl} next request call")
            same((result["role"], result["tool_call_id"]), ("tool", call_id), f"{impl} next request result")
            content = json.loads(result["content"])
            same(bool(content.get("error")), False, f"{impl} successful tool result")
            same(content["files_modified"], [str(target)], f"{impl} resolved write target")
            if creates_file:
                same(content["bytes_written"], len(AFTER.encode()), f"{impl} whole-file byte count")
            else:
                same((content["success"], content.get("no_change", False)), (True, False),
                     f"{impl} applied replacement")

        rows = [row for row in stored_rows(home) if row["active"]]
        *submits, staged_row, result_row, final_row = rows
        same([row["role"] for row in rows[-3:]], ["assistant", "tool", "assistant"], f"{impl} stored tool round")
        same(bool(submits) and all(row["role"] == "user" for row in submits), True, f"{impl} stored submit prefix")
        _validate_row_identity(rows)
        stored_call, = staged_row["tool_calls"]
        same((stored_call["id"], stored_call["function"]["name"],
              json.loads(stored_call["function"]["arguments"])),
             (call_id, name, args), f"{impl} stored call")
        same((result_row["tool_call_id"], result_row["content"]), (call_id, result["content"]), f"{impl} stored result")
        same(final_row["content"], ANSWER, f"{impl} stored final answer")

        groups = check_events([event for event in ws.events if event["type"].startswith("tool.")], [call_id])
        start, *_, complete = groups[call_id]
        for event in (start, complete):
            same((event["payload"]["name"], event["payload"]["args"]), (name, args), f"{impl} {event['type']}")
        same(complete["payload"]["result"], content, f"{impl} public tool result")
        diff = re.sub(r"\x1b\[[0-9;]*m", "", complete["payload"]["inline_diff"])
        changed = [line for line in diff.splitlines() if line.startswith(("+", "-"))]
        same(changed, ["+" + AFTER.rstrip()] if creates_file else ["-" + BEFORE.rstrip(), "+" + AFTER.rstrip()],
             f"{impl} public edit diff")
        same(target.read_bytes(), AFTER.encode(), f"{impl} final disk bytes")

        probes = [json.loads(line) for line in (home / "probe.jsonl").read_text(encoding="utf-8").splitlines()]
        owner = ws.pid if rust else host_pid
        same([(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"],
             [(rust, "tool_bridge.v1" if rust else None)], f"{impl} negotiated host")
        same([(p["pid"], p["session"], p["resolved"], p["choice"]) for p in probes if p["kind"] == "write_approval"],
             [(owner, SESSION_KEY, True, "once")], f"{impl} approval owner")
        same([(p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch"],
             [(owner, name)], f"{impl} actual registry dispatch")
        same([p["pid"] for p in probes if p["kind"] == "write_effect"], [owner], f"{impl} actual disk write count")
        same([p["call_id"] for p in probes if p["kind"] == "result"], [call_id] if rust else [],
             f"{impl} bridged result delivery")
        observed[impl] = (content, [row["content"] for row in submits])
        if not rust:
            # Reuse the same absolute cwd for the second arm's path-bearing results.
            workspace.rename(root / "python-workspace")
            TEXT_CACHE.clear()
            PROCESS_STORE.reset()

    same(observed["rust"], observed["python"], f"{name} model/store/public result parity")


if __name__ == "__main__":
    harness._serve()
