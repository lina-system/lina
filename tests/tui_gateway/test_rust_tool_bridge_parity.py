"""Exercise the negotiated file-tool bridge through the public dashboard WebSocket."""

from __future__ import annotations

import json
import os
import shutil
import signal
from collections import Counter, defaultdict
from difflib import SequenceMatcher
from hashlib import sha256
from pathlib import Path

import pytest

from hermes_state_store import TEXT_CACHE, StoreUnavailableError
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway._parity_network_guard import build_network_guard, guarded_arm
from tests.tui_gateway._rust_tool_bridge_ws import ADMITTED, _record, dashboard_ws
from tests.tui_gateway._turn_host_parity_support import ROOT, SESSION_KEY, SID, Json, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_turn_host_parity import _config, _host_pid, _normalized, _validate_row_identity
from tests.waiting import wait_until
from tools.tool_result_storage import extract_persisted_path

pytestmark = pytest.mark.platforms("linux")
UNKNOWN = "parity_unknown_tool"
ANSWER = "Synthetic bridge round complete."
TAIL = "end of synthetic read"
HIT = "sample hit " + "s" * 120
REASONING = "Synthetic reasoning for the read."
DETAILS = [{"type": "reasoning.summary", "summary": "Synthetic summary.", "index": 0}]
WRITE_TOOLS = ("write_file", "patch")
EXCLUDED = (
    "terminal", "clarify", "todo_list", "memory", "session_search",
    "delegate_task", "execute_code", "tool_call", "tool_search", "computer_use",
    "mcp_parity_lookup", "parity_plugin_lookup", "image",
)
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jN1sAAAAASUVORK5CYII="


def _prompt_line_labels(lines):
    labels = ("Model:", "Provider:", "Platform:", "You are powered by", "Current date:", "Workspace:")
    return ",".join(next((label for label in labels if line.startswith(label)),
                         sha256(line.encode()).hexdigest()[:12]) for line in lines)


def same(observed, expected, surface):
    """Report the first mismatching field without printing tool inputs or output."""
    if type(observed) is type(expected):
        if isinstance(expected, dict) and observed.keys() == expected.keys():
            for key, value in expected.items():
                same(observed[key], value, f"{surface}.{key}")
            return
        if isinstance(expected, (tuple, list)) and len(observed) == len(expected):
            for index, (left, right) in enumerate(zip(observed, expected, strict=True)):
                same(left, right, f"{surface}[{index}]")
            return
        if observed == expected:
            return
    if surface.endswith(".messages[0].content") and isinstance(expected, str) and isinstance(observed, str):
        python, rust = expected.splitlines(), observed.splitlines()
        groups = []
        for kind, start, end, left, right in SequenceMatcher(None, python, rust, autojunk=False).get_opcodes():
            if kind == "equal":
                continue
            groups.append(f"{kind} python@{start + 1}={_prompt_line_labels(python[start:end])} "
                          f"rust@{left + 1}={_prompt_line_labels(rust[left:right])}")
        surface += " (" + " | ".join(groups) + ")"
    pytest.fail(f"Mismatch at {surface}", pytrace=False)


@pytest.fixture(scope="module")
def network_guard(tmp_path_factory):
    return build_network_guard(tmp_path_factory.mktemp("bridge-network"))


@pytest.fixture
def binary():
    return Path(shutil.which("lina-turn-host") or ROOT / "target/debug/lina-turn-host").resolve(strict=True)


def script(case):
    def call(name, args):
        return {"id": f"call_{name}", "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)}}

    read = call("read_file", {"path": "a.txt"})
    search = call("search_files", {"pattern": "sample hit", "path": ".", "file_glob": "b.txt"})
    return {
        "single_read": (read,), "single_search": (search,), "two_calls": (read, search),
        "mixed_invalid": (read, call(UNKNOWN, {})), "reasoning_read": (read,),
    }[case]


def install_terminal_probe() -> None:
    from tui_gateway.host_supervisor import HostSupervisor

    submitted_ids: dict[HostSupervisor, str] = {}
    send = HostSupervisor._send_frame
    handle = HostSupervisor._handle_host_frame

    def record_start(host: HostSupervisor, frame: Json) -> None:
        if frame["type"] == "turn.start":
            submitted_ids[host] = str(frame["request_id"])
        send(host, frame)

    def record_terminal(host: HostSupervisor, frame: Json) -> None:
        if frame["type"] in ("turn.end", "turn.error"):
            request_id = frame.get("request_id")
            _record("terminal", type=frame["type"], same_turn=bool(request_id) and request_id == submitted_ids.get(host))
        handle(host, frame)

    HostSupervisor._send_frame = record_start
    HostSupervisor._handle_host_frame = record_terminal


def observe(root, impl, binary, guard, model, *, spill=False, extra=None, kill_after_effect=False,
            record_terminal=False, nonstreaming=False, completion=None, hold_settlement=False):
    workspace = root / "workspace"
    workspace.mkdir(exist_ok=True)
    (workspace / "a.txt").write_text(("r" * 85 + "\n") * 21 + TAIL + "\n", encoding="utf-8")
    (workspace / "b.txt").write_text((HIT + "\n") * 4, encoding="utf-8")
    home = root / "home"
    home.mkdir()
    _config(home, workspace, model.url, impl)
    if nonstreaming:
        path = home / "config.yaml"
        settings = json.loads(path.read_text(encoding="utf-8"))
        settings["model"]["streaming"] = False
        if impl == "python":
            # The SDK omits its default. Ask the loopback provider for the same
            # explicit JSON mode that the native host sends on every request.
            settings["custom_providers"][0]["extra_body"] = {"stream": False}
        path.write_text(json.dumps(settings), encoding="utf-8")
    (home / "models_dev_cache.json").write_text('{"parity":{"models":{}}}')
    options = {"PARITY_SPILL": "1"} if spill else {}
    if extra and extra != "image":
        options["PARITY_EXTRA_SCHEMA"] = extra
    if kill_after_effect:
        options["PARITY_KILL_AFTER_EFFECT"] = "1"
    if record_terminal:
        options["PARITY_RECORD_TERMINAL"] = "1"
    if hold_settlement:
        options["PARITY_HOLD_SETTLEMENT"] = "1"
    try:
        store = PROCESS_STORE.app_dsn()
    except StoreUnavailableError:
        PROCESS_STORE.refused_this_test = False
        pytest.fail("Disposable pgvector store required for bridge parity", pytrace=False)
    with guarded_arm(guard, home, options) as env, dashboard_ws(home, binary, store, env) as ws:
        created = ws.rpc("session.create", cwd=str(workspace), messages=[])
        same((created["session_id"], created["stored_session_id"]), (SID, SESSION_KEY), "session IDs")
        if extra == "image":
            attached = ws.rpc("image.attach_bytes", session_id=SID, filename="sample.png", content_base64=PNG)
            same(attached["attached"], True, "staged image")
        submitted = ws.rpc("prompt.submit", session_id=SID, text="bridge parity")
        same(submitted.get("turn_isolation"), True, "isolated submit")
        host_pid = _host_pid(home, "python" if extra in EXCLUDED else impl, binary)
        after = 0
        if kill_after_effect:
            wait_until((home / "result-ready").is_file, timeout=30, what="parent worker ready to send result")
            durable = [r for r in stored_rows(home) if r["role"] == "tool" and r["active"]]
            same([r["tool_call_id"] for r in durable], ["call_read_file"], "committed effect before kill")
            same(TAIL in durable[0]["content"], True, "successful read before kill")
            os.kill(host_pid, signal.SIGKILL)
            same(ws.finish()["status"], "error", "crashed turn terminal status")
            same(len(model.requests), 1, "model requests before recovery")
            _host_pid(home, "rust", binary, previous=host_pid)
            after = len(ws.events)
            ws.rpc("prompt.submit", session_id=SID, text="Continue after the host exited.")
        finished = ws.finish(after)
        if completion is None:
            same((finished.get("status"), finished.get("text")), ("complete", ANSWER), "terminal UI event")
        else:
            completion.update(status=finished.get("status"), text=finished.get("text"))
        if record_terminal:
            wait_until(
                lambda: '"kind": "terminal"' in (home / "probe.jsonl").read_text(encoding="utf-8"),
                timeout=30, what="host terminal frame",
            )
        # A round trip after completion drains events already queued on this socket.
        ws.rpc("gateway.ping")
    rows = stored_rows(home)
    if model.errors:
        pytest.fail("Unexpected loopback model request", pytrace=False)
    probes = [json.loads(line) for line in (home / "probe.jsonl").read_text().splitlines()]
    tools = [event for event in ws.events if event["type"].startswith("tool.")]
    return list(model.requests), rows, tools, probes, ws.pid, host_pid


def check_surface(request, excluded=None):
    names = sorted(schema["function"]["name"] for schema in request["tools"])
    extra = [excluded] if excluded and excluded != "image" else []
    same(names, sorted([*ADMITTED, *extra]), "advertised schemas")


def check_events(events, valid):
    groups = defaultdict(list)
    seen_ids = []
    for event in events:
        same(event["session_id"], SID, "event session")
        # This session-wide replay sequence also counts non-tool events. Keep
        # order within each call while allowing two independent tools to overlap.
        seen_ids.append(event["seq"])
        event = {key: value for key, value in event.items() if key != "seq"}
        payload = event["payload"]
        key = payload.get("tool_id") or payload["name"]
        groups[key].append(event)
    same(len(set(seen_ids)), len(seen_ids), "distinct UI event sequences")
    for kind in ("tool.start", "tool.complete"):
        ids = [e["payload"]["tool_id"] for e in events if e["type"] == kind]
        same(sorted(ids), sorted(valid), f"{kind} IDs")
    for call_id in valid:
        kinds = [e["type"] for e in groups[call_id]]
        same((kinds[0], kinds[-1]), ("tool.start", "tool.complete"), "per-call UI order")
    return dict(groups)


def check_round(run, calls, home, impl, spill):
    requests, rows, events, probes, parent_pid, host_pid = run
    same(len(requests), 2, "model request count")
    check_surface(requests[0])
    ids = [c["id"] for c in calls]
    valid = [c["id"] for c in calls if c["function"]["name"] in ADMITTED]
    delivery = [i for i in ids if i not in valid] + valid
    messages = requests[1]["messages"]
    assistant, *results = messages[-(len(ids) + 1):]
    same(assistant["role"], "assistant", "next request tool-call role")
    for field in ("id", "type"):
        same([call[field] for call in assistant["tool_calls"]], [call[field] for call in calls], f"staged {field}")
    for staged, scripted in zip(assistant["tool_calls"], calls, strict=True):
        same(staged["function"]["name"], scripted["function"]["name"], "staged name")
        same(json.loads(staged["function"]["arguments"]), json.loads(scripted["function"]["arguments"]),
             "staged argument values")
    same([r["role"] for r in results], ["tool"] * len(ids), "next request tool roles")
    same([r["tool_call_id"] for r in results], delivery, "next request tool order")
    live = [row for row in rows if row["active"]]
    prefix = live[:-(len(ids) + 2)]
    same(bool(prefix) and all(row["role"] == "user" for row in prefix), True, "stored submit prefix")
    staged_row, *stored_results, final_row = live[len(prefix):]
    same((staged_row["role"], final_row["role"]), ("assistant", "assistant"), "stored assistant roles")
    same([r["role"] for r in stored_results], ["tool"] * len(ids), "stored tool roles")
    _validate_row_identity(live)
    same(live[-1]["content"], ANSWER, "stored answer")
    same([c["id"] for c in staged_row["tool_calls"]], ids, "stored assistant call order")
    for row, result in zip(stored_results, results, strict=True):
        same((row["tool_call_id"], row["content"]), (result["tool_call_id"], result["content"]), "store vs model")
    contents = {r["tool_call_id"]: r["content"] for r in results}
    if "call_search_files" in contents:
        found = json.loads(contents["call_search_files"])
        same(found.get("total_count"), 4, f"{impl} search hit count")
        same([m["content"] for m in found["matches"]], [HIT] * 4, f"{impl} search hit content")
    if spill:
        archive = extract_persisted_path(contents["call_read_file"])
        if not archive or not Path(archive).resolve().is_relative_to(home.resolve()):
            pytest.fail("Next request did not reference the final batch spill", pytrace=False)
        raw_read = Path(archive).read_text(encoding="utf-8")
        sizes = (len(raw_read), len(contents["call_search_files"]))
        same(max(sizes) <= 2500 < sum(sizes), True, "aggregate-only spill threshold")
        same(TAIL in raw_read and TAIL not in contents["call_read_file"], True, "archived read tail")
    elif "call_read_file" in contents:
        same(TAIL in json.loads(contents["call_read_file"])["content"], True, "read content")
    if len(valid) != len(ids):
        same(UNKNOWN in contents[f"call_{UNKNOWN}"] and "does not exist" in contents[f"call_{UNKNOWN}"],
             True, "unknown name error row")
    rust = impl == "rust"
    starts = [(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"]
    same(starts, [(rust, "tool_bridge.v1" if rust else None)], "selected host and turn plan")
    same([p["ids"] for p in probes if p["kind"] == "batch" and p["pid"] == parent_pid],
         [valid] if rust else [], "parent batch")
    executions = Counter((p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch")
    same(executions, Counter((parent_pid if rust else host_pid, c["function"]["name"]) for c in calls
                             if c["id"] in valid), "actual tool executions")
    returned = [(p["call_id"], p["spill"]) for p in probes if p["kind"] == "result"]
    same(returned, [(i, spill and i == "call_read_file") for i in delivery] if rust else [], "pipe results")
    if rust:
        same([p["kind"] for p in probes if p["kind"] in {"batch_complete", "result"}],
             ["batch_complete", *(["result"] * len(ids))], "batch completed before first pipe result")
    return requests[0], requests[1], rows, check_events(events, valid)


@pytest.mark.parametrize("case", ("single_read", "single_search", "two_calls", "mixed_invalid", "reasoning_read"))
def test_ws_tool_bridge_parity(case, tmp_path, binary, network_guard):
    calls = script(case)
    spill = case == "two_calls"
    reply = (Reply(calls=calls, reasoning_content=REASONING, reasoning_details=DETAILS)
             if case == "reasoning_read" else Reply(calls=calls))
    with loopback_model((reply, Reply(text=ANSWER))) as model:
        runs = {}
        for impl in ("python", "rust"):
            run = observe(tmp_path, impl, binary, network_guard, model, spill=spill)
            home = tmp_path / "home"
            runs[impl] = check_round(run, calls, home, impl, spill)
            if case == "reasoning_read":
                _, followup, rows, _ = runs[impl]
                replay = next(row for row in followup["messages"] if row.get("tool_calls"))
                stored = next(row for row in rows if row.get("tool_calls"))
                same(stored["reasoning"], REASONING + "\n\n" + DETAILS[0]["summary"], f"{impl} derived reasoning")
                same(stored["reasoning_content"], REASONING, f"{impl} stored reasoning")
                details = stored["reasoning_details"]
                same(json.loads(details) if isinstance(details, str) else details, DETAILS, f"{impl} stored details")
                same(replay.get("reasoning_content"), REASONING, f"{impl} replay reasoning")
                same(replay.get("reasoning"), REASONING, f"{impl} replay alias")
                same("reasoning_details" in replay, False, f"{impl} local route details policy")
            if impl == "python":
                # Keep path-bearing prompts and spill references byte-identical.
                home.rename(tmp_path / "python-home")
                TEXT_CACHE.clear()
                PROCESS_STORE.reset()
                with model.condition:
                    model.requests.clear()
        failures = []
        for surface, python, rust in zip(("model requests[0]", "model requests[1]", "stored rows", "tool events"),
                                         runs["python"], runs["rust"], strict=True):
            try:
                same(_normalized(rust), _normalized(python), surface)
            except pytest.fail.Exception as exc:
                failures.append(str(exc))
                if surface == "tool events":
                    for host, groups in (("python", python), ("rust", rust)):
                        counts = Counter(e["type"] for group in groups.values() for e in group)
                        failures.append(f"Mismatch at {host} event counts {dict(counts)}")
        if failures:
            pytest.fail("\n".join(failures), pytrace=False)


def test_dashboard_stop_during_settlement_leaves_no_host(tmp_path, binary, network_guard):
    with loopback_model((Reply(calls=script("single_read")), Reply(text=ANSWER))) as model:
        # The dashboard_ws exit checks fail if any host outlives the dashboard.
        observe(tmp_path, "python", binary, network_guard, model, hold_settlement=True)


@pytest.mark.parametrize("extra", (*WRITE_TOOLS, *EXCLUDED))
def test_capability_selects_host_before_turn_start(extra, tmp_path, binary, network_guard):
    with loopback_model((Reply(text=ANSWER),)) as model:
        requests, _, _, probes, _, _ = observe(tmp_path, "rust", binary, network_guard, model, extra=extra)
    same(len(requests), 1, "routed turn model count")
    check_surface(requests[0], extra)
    rust = extra in WRITE_TOOLS
    same([(p["kind"], p.get("rust"), p.get("bridge")) for p in probes],
         [("start", rust, "tool_bridge.v1" if rust else None)], "pre-start route")


def test_sigkill_after_parent_effect_recovers_next_turn(tmp_path, binary, network_guard):
    with loopback_model((Reply(calls=script("single_read")), Reply(text=ANSWER))) as model:
        requests, rows, events, probes, parent, _ = observe(
            tmp_path, "rust", binary, network_guard, model, kill_after_effect=True,
        )
    same(len(requests), 2, "one request per turn")
    same([(p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch"],
         [(parent, "read_file")], "parent effect executed exactly once across recovery")
    same([p["ids"] for p in probes if p["kind"] == "batch"], [["call_read_file"]], "no batch replay")
    same([p["kind"] for p in probes if p["kind"] == "result"], [], "no result delivered to dead host")
    same([(p["type"], p["same_turn"]) for p in probes if p["kind"] == "terminal"],
         [("turn.error", True), ("turn.end", True)], "one terminal frame for each submitted turn")
    same([(p["type"], p["same_turn"]) for p in probes if p["kind"] == "terminal"],
         [("turn.error", True), ("turn.end", True)], "one terminal frame for each submitted turn")
    same([(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"],
         [(True, "tool_bridge.v1")] * 2, "bridge on original and recovered turns")
    check_events(events, ["call_read_file"])
    live = [r for r in rows if r["active"]]
    same([r["tool_call_id"] for r in live if r["role"] == "tool"], ["call_read_file"], "stored effects")
    same((live[-1]["role"], live[-1]["content"]), ("assistant", ANSWER), "durable recovered answer")


def _compare_parity_runs(runs):
    failures = []
    for surface, python, rust in zip(("model requests", "stored rows", "tool events"),
                                     runs["python"], runs["rust"], strict=True):
        try:
            same(_normalized(rust), _normalized(python), surface)
        except pytest.fail.Exception as exc:
            failures.append(str(exc))
            if surface == "tool events":
                for host, groups in (("python", python), ("rust", rust)):
                    counts = Counter(e["type"] for group in groups.values() for e in group)
                    failures.append(f"Mismatch at {host} event counts {dict(counts)}")
    if failures:
        pytest.fail("\n".join(failures), pytrace=False)


def _followup_script(case):
    read_call = script("single_read")[0]
    if case == "duplicate_calls":
        dup = {"id": "call_read_dup", "type": "function",
               "function": {"name": "read_file", "arguments": '{"path": "a.txt"}'}}
        return (Reply(calls=(read_call, dup)), Reply(text=ANSWER))
    if case == "malformed_arguments":
        malformed = {"id": "call_read_file", "type": "function",
                     "function": {"name": "read_file", "arguments": '{"path":}'}}
        return (Reply(calls=(malformed,)), Reply(calls=(read_call,)), Reply(text=ANSWER))
    if case == "bare_marker":
        return (Reply(text="[read_file]", calls=(read_call,)), Reply(text=ANSWER))
    raise AssertionError(f"Unknown followup case: {case}")


@pytest.mark.parametrize("case", ("duplicate_calls", "malformed_arguments", "bare_marker"))
def test_ws_tool_bridge_followup_parity(case, tmp_path, binary, network_guard):
    replies = _followup_script(case)
    with loopback_model(replies) as model:
        runs = {}
        for impl in ("python", "rust"):
            requests, rows, events, probes, parent_pid, host_pid = observe(
                tmp_path, impl, binary, network_guard, model, record_terminal=True,
                # Let tool validation handle malformed JSON before any streaming
                # assembly can classify it as a truncated response.
                nonstreaming=case == "malformed_arguments",
            )
            home = tmp_path / "home"
            expected_requests = 3 if case == "malformed_arguments" else 2
            same(len(requests), expected_requests, f"{impl} {case} request count")
            check_surface(requests[0])
            same([(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"],
                 [(impl == "rust", "tool_bridge.v1" if impl == "rust" else None)], f"{impl} selected host")
            same([(p["type"], p["same_turn"]) for p in probes if p["kind"] == "terminal"],
                 [("turn.end", True)], f"{impl} same-turn terminal frames")
            if case == "malformed_arguments":
                same([request["stream"] for request in requests], [False] * 3,
                     f"{impl} malformed JSON uses complete responses")
                same(requests[1], requests[0], f"{impl} retry model requests[0]")
            executions = Counter((p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch")
            same(executions, Counter({(parent_pid if impl == "rust" else host_pid, "read_file"): 1}),
                 f"{impl} {case} single tool execution")
            live = [r for r in rows if r["active"]]
            _validate_row_identity(live)
            same(live[-1]["content"], ANSWER, f"{impl} {case} final answer")
            for surface, messages in (("store", live), ("model", requests[-1]["messages"])):
                rounds = [row for row in messages if row.get("tool_calls")]
                same([[c["id"] for c in row["tool_calls"]] for row in rounds],
                     [["call_read_file"]], f"{impl} {case} {surface} call IDs")
                same([row["tool_call_id"] for row in messages if row["role"] == "tool"],
                     ["call_read_file"], f"{impl} {case} {surface} tool result")
                if case == "bare_marker":
                    same(rounds[0]["content"], "", f"{impl} bare marker cleared in {surface}")
            runs[impl] = (requests, rows, check_events(events, ["call_read_file"]))
            if impl == "python":
                home.rename(tmp_path / f"python-{case}-home")
                TEXT_CACHE.clear()
                PROCESS_STORE.reset()
                with model.condition:
                    model.requests.clear()
    _compare_parity_runs(runs)


def test_ws_truncated_arguments_parity(tmp_path, binary, network_guard):
    from agent.turn_failure_copy import FAILED_TURN_NOTICE, site_copy

    call = script("single_read")[0]
    call["function"]["arguments"] = '{"path":'
    observations = {}
    for impl in ("python", "rust"):
        completion = {}
        with loopback_model((Reply(calls=(call,)),)) as model:
            requests, rows, events, probes, _, _ = observe(
                tmp_path, impl, binary, network_guard, model, nonstreaming=True,
                record_terminal=True, completion=completion,
            )
        frames = [(p["type"], p["same_turn"]) for p in probes if p["kind"] == "terminal"]
        observations[impl] = {
            "terminal": frames, "completion": completion, "requests": len(requests),
            "rows": [(r["role"], r["content"], r.get("tool_calls")) for r in rows],
        }
        print(impl, json.dumps(observations[impl], ensure_ascii=False), flush=True)
        assert [request["stream"] for request in requests] == [False]
        assert completion == {"status": "error", "text": site_copy("truncated_unreported")}
        assert [(r["role"], r["content"], r.get("tool_calls")) for r in rows if r["role"] != "user"] == [
            ("assistant", FAILED_TURN_NOTICE, None),
        ]
        assert frames == [("turn.end", True)]
        assert [(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"] == [
            (impl == "rust", "tool_bridge.v1" if impl == "rust" else None),
        ]
        assert not events
        if impl == "python":
            (tmp_path / "home").rename(tmp_path / "python-home")
            TEXT_CACHE.clear()
            PROCESS_STORE.reset()
    assert observations["rust"] == observations["python"]
