"""Implementation of the opt-in /api/ws benchmark in test_turn_host_parity."""

from __future__ import annotations

import hashlib
import json
import math
import os
import platform
import re
import shutil
import sys
from collections import Counter, defaultdict
from contextlib import contextmanager
from itertools import zip_longest
from pathlib import Path
from tempfile import mkdtemp
from time import monotonic, monotonic_ns
from unittest.mock import patch

import pytest

from hermes_state_store import TEXT_CACHE
from measure.host_metrics import TICKS, Process, registered_host
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _bridge_overhead_dashboard as surface
from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway import test_rust_tool_bridge_parity as parity
from tests.tui_gateway._parity_network_guard import build_network_guard, guarded_arm
from tests.tui_gateway._rust_tool_bridge_faults import probe_receipts, rust_binary, submit
from tests.tui_gateway._turn_host_fixture_clock import session_noon
from tests.tui_gateway._turn_host_parity_support import (
    SESSION_KEY, SID, TIMEOUT, ModelHandler, Reply, loopback_model, stored_rows,
)
from tests.tui_gateway.test_turn_host_parity import _config, _host_pid, _normalized

PROBE = "Confirm this new turn is writable."
PROBE_ANSWER = "Fresh turn confirmed."
TEMPERATURES = ("cold", "warm")
HOSTS = ("python", "rust")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


class TimedConnection:
    """Timestamp at recv, including events consumed while waiting for an RPC ack."""

    def __init__(self, connection):
        self.connection = connection
        self.frames = []

    def send(self, data):
        return self.connection.send(data)

    def recv(self, *, timeout):
        data = self.connection.recv(timeout=timeout)
        self.frames.append((monotonic_ns(), json.loads(data)))
        return data


def public_idle(ws):
    deadline = monotonic() + TIMEOUT
    while monotonic() < deadline:
        sessions = ws.rpc("session.active_list", current_session_id=SID)["sessions"]
        if next(row for row in sessions if row["id"] == SID)["status"] == "idle":
            return ws.connection.frames[-1][0]
    raise TimeoutError("parent did not report the measured session idle")


def idle_event(frame):
    event = frame.get("params", {})
    return (event.get("session_id") == SID and event.get("type") == "session.info"
            and event.get("payload", {}).get("running") is False)


def memory(pid):
    fields = Path(f"/proc/{pid}/status").read_text().splitlines()
    return {line.split(":")[0]: int(line.split()[1]) / 1024
            for line in fields if line.startswith(("VmRSS:", "VmHWM:"))}


def timings(ns):
    started, completed, writable = ns["submit"], ns["public_terminal"], ns["next_admission_reply"]
    settled, probe_sent = ns["parent_idle_reply"], ns["next_submit"]
    result = {
        "first_event_ms": (ns["first_event"] - started) / 1e6,
        "tool_complete_to_terminal_ms": (completed - ns["tool_complete"]) / 1e6,
        "turn_ms": (completed - started) / 1e6,
        "public_settlement_ms": (completed - started) / 1e6,
        "terminal_to_idle_event_ms": (ns["idle_event"] - completed) / 1e6,
        "terminal_to_parent_idle_ms": (settled - completed) / 1e6,
        "settled_to_probe_send_ms": (probe_sent - settled) / 1e6,
        "next_writable_ms": (writable - started) / 1e6,
        "terminal_to_next_writable_ms": (writable - completed) / 1e6,
        "probe_ack_ms": (writable - probe_sent) / 1e6,
    }
    # Strict: the probe is sent after the terminal, so equal values mean one clock was reused.
    assert result["next_writable_ms"] > result["public_settlement_ms"], "next writable must follow public settlement"
    return result


def run_turn(ws, home, impl, temperature, binary, arm):
    stats = arm["metrics"]
    child = registered_host(home, SID, impl)
    assert (child is None) == (temperature == "cold"), "unexpected starting host temperature"
    parent = Process.read(ws.pid)
    before = {"parent": memory(parent.pid), "child": memory(child.pid) if child else None}
    clock = TimedConnection(ws.connection)
    ws.connection = clock
    started = monotonic_ns()
    submit(ws, "bridge parity")
    terminal = ws.finish()
    assert (terminal["status"], terminal["text"]) == ("complete", parity.ANSWER), "primary terminal"
    completed = next(at for at, frame in clock.frames if frame.get("method") == "event"
                     and frame["params"].get("session_id") == SID and frame["params"]["type"] == "message.complete")
    if not any(at > completed and idle_event(frame) for at, frame in clock.frames):
        ws._until(idle_event)
    settled = public_idle(ws)
    offset = len(ws.events)
    probe_sent = monotonic_ns()
    submit(ws, PROBE)
    writable = clock.frames[-1][0]
    probe_end = ws.finish(offset)
    assert (probe_end["status"], probe_end["text"]) == ("complete", PROBE_ANSWER), "probe terminal"
    public_idle(ws)
    # Resource counters span both completed turns. No /proc or registry I/O between
    # the primary terminal, the public idle reply and the fresh prompt admission.
    pid = _host_pid(home, impl, binary)
    for label, proc, baseline in (("parent", Process.read(ws.pid), parent), ("child", Process.read(pid), child)):
        stats[f"{label}_turn_and_probe_cpu_ms"] = sum(proc.cpu_ms(baseline).values())
        after = memory(proc.pid)
        stats[f"{label}_rss_before_mib"] = before[label]["VmRSS"] if before[label] else None
        stats[f"{label}_rss_after_probe_mib"] = after["VmRSS"]
        stats[f"{label}_lifetime_peak_rss_mib"] = after["VmHWM"]
    idle = next(at for at, frame in clock.frames if at > completed and idle_event(frame))
    events = [(at, frame["params"]) for at, frame in clock.frames if at <= completed
              and frame.get("method") == "event" and frame["params"].get("session_id") == SID]
    tool_end = next(at for at, e in events if e["type"] == "tool.complete")
    first_at, first_event = next((at, event) for at, event in events
                                if event["type"].startswith(("message.", "tool.", "thinking.", "reasoning.")))
    arm["observer_ns"] = dict(submit=started, first_event=first_at, tool_complete=tool_end,
                              public_terminal=completed, idle_event=idle, parent_idle_reply=settled,
                              next_submit=probe_sent, next_admission_reply=writable)
    stats.update(timings(arm["observer_ns"]))
    return pid, completed, first_event["type"], [e for _, e in events if e["type"].startswith("tool.")]


@contextmanager
def measured_model(calls):
    sizes = []
    send = ModelHandler._send

    def observe(handler, status, content_type, data, *args):
        sizes.append((int(handler.headers["Content-Length"]), len(data), hashlib.sha256(data).hexdigest(),
                      monotonic_ns()))
        return send(handler, status, content_type, data, *args)

    with patch.object(ModelHandler, "_send", observe), loopback_model((
        Reply(calls=calls), Reply(text=parity.ANSWER), Reply(text=PROBE_ANSWER),
    )) as model:
        yield model, sizes


def observe(home, workspace, model, sizes, guard, binary, store, calls, arm):
    impl, temperature = arm["host"], arm["temperature"]
    stats = arm["metrics"]
    _config(home, workspace, model.url, "python")
    (home / "models_dev_cache.json").write_text('{"parity":{"models":{}}}')
    arm["profile_sha256"] = digest({
        str(p.relative_to(home)): p.read_bytes().hex() for p in home.rglob("*") if p.is_file()
    })
    options = {"BENCHMARK_HOST": impl, "BENCHMARK_TEMPERATURE": temperature, "BENCHMARK_ENDPOINT": model.url,
               "GIT_CEILING_DIRECTORIES": str(workspace.parent)}
    with guarded_arm(guard, home, options) as env, dashboard.dashboard_ws(home, binary, store, env) as ws:
        created = ws.rpc("session.create", cwd=str(workspace), messages=[])
        assert (created["session_id"], created["stored_session_id"], created["message_count"]) == (SID, SESSION_KEY, 0)
        pid, terminal_ns, arm["first_event_type"], events = run_turn(ws, home, impl, temperature, binary, arm)
        registry = next(p for p in (home / "state").glob("*host*.json")
                        if json.loads(p.read_text()).get("host_pid") == pid)
        arm["revision"] = json.loads(registry.read_text())["build_sha"]
        assert re.fullmatch("[0-9a-f]{40}", arm["revision"]) and int(arm["revision"], 16), "unknown build"
    assert len(sizes) == len(model.requests) == 3 and not model.errors, "unexpected model traffic"
    last_user = next(row for row in reversed(model.requests[-1]["messages"]) if row["role"] == "user")
    assert PROBE in last_user["content"].splitlines(), "admission did not deliver the fresh prompt"
    rows = stored_rows(home)
    probe_index = next(i for i, row in enumerate(rows) if row["role"] == "user" and row["content"] == PROBE)
    assert rows[-1]["content"] == PROBE_ANSWER, "fresh turn was not committed"
    rows = rows[:probe_index]
    receipts = probe_receipts(home)
    starts = [i for i, r in enumerate(receipts) if r["kind"] == "start"]
    assert len(starts) == 2, "unexpected host start count"
    primary = receipts[:starts[1]]
    execution = [r for r in primary if r["kind"] == "dispatch"]
    stats["effects"] = len(execution)
    stats["duplicate_effects"] = max(0, len(execution) - 1)
    arm["execution_pids"] = [r["pid"] for r in execution]
    arm.update(parent_pid=ws.pid, child_pid=pid, actual_host="rust" if primary[starts[0]]["rust"] else "python")
    stats["fallback"] = int(arm["actual_host"] != impl)
    stats["transcript_rows"] = len(rows)
    stats["execute_ms"] = sum(r["elapsed_ns"] for r in primary if r["kind"] == "execution") / 1e6
    hellos = [r for r in primary if r["kind"] == "hello"]
    assert len(hellos) == 1, "unexpected host generations"
    arm["setup_or_turn_spawn_hello_ms"] = hellos[0]["elapsed_ns"] / 1e6
    if temperature == "cold":
        stats["spawn_hello_ms"] = arm["setup_or_turn_spawn_hello_ms"]
    pipe, = (r for r in primary if r["kind"] == "pipe")
    for unit in ("frames", "bytes"):
        arm[f"ipc_{unit}_by_kind"] = pipe[unit]
        for direction in ("in", "out"):
            stats[f"ipc_{direction}_{unit}"] = sum(v for k, v in pipe[unit].items() if k.startswith(direction + "."))
    stats["model_request_bytes"] = sum(size[0] for size in sizes[:2])
    stats["model_response_bytes"] = sum(size[1] for size in sizes[:2])
    arm["observer_ns"]["final_model_send_start"] = sizes[1][3]
    stats["model_reply_to_public_settlement_ms"] = (terminal_ns - sizes[1][3]) / 1e6
    surfaces = parity.check_round((model.requests[:2], rows, events, primary, ws.pid, pid), calls, home, impl, False)
    arm["hashes"] = {name: digest(_normalized(value)) for name, value in
                     zip(("first_request", "second_request", "transcript", "tool_events"), surfaces, strict=True)}
    arm["hashes"]["model_response_bodies"] = digest([s[2] for s in sizes[:2]])
    return [digest(row) for row in _normalized(rows)]


def quantiles(values):
    ordered = sorted(values)
    return {"n": len(ordered), **{f"p{p}": ordered[math.ceil(len(ordered) * p / 100) - 1] for p in (50, 95)}}


def summarize(rows):
    samples = defaultdict(lambda: defaultdict(list))
    counts = defaultdict(Counter)
    for row in rows:
        group = f"{row['temperature']}/{row['host']}"
        counts[group]["attempted"] += 1
        counts[group][row["status"]] += 1
        counts[group]["timeouts"] += int(row.get("failure") == "TimeoutError")
        counts[group].setdefault("failed", 0)
        counts[group].setdefault("success", 0)
        if row["status"] == "success":
            for metric, value in row["metrics"].items():
                if value is not None:
                    samples[group][metric].append(value)
    deltas = []
    for a, b in zip(rows[::2], rows[1::2], strict=True):
        py, rust = (a, b) if a["host"] == "python" else (b, a)
        if py["status"] == rust["status"] == "success":
            diff = {k: v - py["metrics"][k] for k, v in rust["metrics"].items()
                    if v is not None and py["metrics"].get(k) is not None}
            deltas.append({"temperature": a["temperature"], "block": a["block"], "pair": a["pair"], "metrics": diff})
            for metric, value in diff.items():
                samples[f"{a['temperature']}/rust-minus-python"][metric].append(value)
    return {"counts": counts, "paired_deltas": deltas, "groups": {
        group: {k: quantiles(v) for k, v in metrics.items()} for group, metrics in samples.items()
    }}


def run(root, blocks, pairs, store):
    binary = rust_binary()
    guard = build_network_guard(root)
    workspace = root / "workspace"
    workspace.mkdir()
    (workspace / "a.txt").write_text(parity.TAIL + "\n")
    calls = parity.script("single_read")
    rows = []
    revision = profile = None
    with measured_model(calls) as (model, sizes), patch.object(dashboard, "MODULE", surface.__name__):
        for block in range(blocks):
            for pair in range(pairs):
                for temperature in (TEMPERATURES if (block + pair) % 2 == 0 else TEMPERATURES[::-1]):
                    hosts = HOSTS if (block + pair + TEMPERATURES.index(temperature)) % 2 == 0 else HOSTS[::-1]
                    row_hashes = {}
                    for impl in hosts:
                        arm = dict(block=block + 1, pair=pair + 1, temperature=temperature,
                                   host=impl, order=hosts.index(impl) + 1, status="failed", metrics={})
                        rows.append(arm)
                        TEXT_CACHE.clear()
                        PROCESS_STORE.reset()
                        with model.condition:
                            model.requests.clear()
                            model.errors.clear()
                            sizes.clear()
                        home = root / "home"
                        home.mkdir()
                        try:
                            row_hashes[impl] = observe(home, workspace, model, sizes, guard, binary, store, calls, arm)
                            revision = revision or arm["revision"]
                            profile = profile or arm["profile_sha256"]
                            assert (arm["revision"], arm["profile_sha256"]) == (revision, profile), "inputs changed"
                            arm["status"] = "success"
                        except (AssertionError, TimeoutError, pytest.fail.Exception) as exc:
                            if "Forbidden parity connection" in str(exc):
                                raise
                            arm["failure"] = type(exc).__name__
                            arm["failure_site"] = _failure_site(exc)
                            if (home / "probe.jsonl").is_file():
                                receipts = probe_receipts(home)
                                first = next((r for r in receipts if r["kind"] == "start"), None)
                                if first is not None:
                                    arm["actual_host"] = "rust" if first["rust"] else "python"
                                    arm["metrics"]["fallback"] = int(arm["actual_host"] != impl)
                        finally:
                            shutil.rmtree(home)
                    a, b = rows[-2:]
                    if a["status"] == b["status"] == "success":
                        mismatches = [k for k in a["hashes"] if a["hashes"][k] != b["hashes"][k]]
                        for arm in (a, b):
                            arm["metrics"]["transcript_mismatches"] = sum(
                                left != right for left, right in zip_longest(row_hashes["python"], row_hashes["rust"])
                            )
                            if mismatches:
                                arm.update(status="failed", mismatched_surfaces=mismatches)
                    with (root / "arms.jsonl").open("a") as out:
                        for arm in (a, b):
                            out.write(json.dumps(arm) + "\n")
                    print(f"{temperature} block {block+1} pair {pair+1}: {a['status']}, {b['status']}", flush=True)
    report = {**summarize(rows), "blocks": blocks, "pairs_per_block": pairs, "revision": revision,
              "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "python": sys.version,
              "kernel": platform.release(), "machine": platform.machine(), "clock_ticks_per_s": TICKS,
              "scenario": "single sequential bridged read_file, two model requests, one excluded writability probe",
              "warmup_turns": 0, "warm_setup": "start and validate host hello before first prompt on empty draft",
              "public_clock": "observer monotonic_ns; first message/tool/thinking/reasoning event received for SID",
              "turn_ms": "primary submit to public message.complete receipt (public settlement)",
              "public_settlement_ms": "same public submit-to-terminal interval as #872 turn_ms",
              "model_reply_to_public_settlement_ms": "last primary HTTP response send start to public terminal receipt",
              "terminal_to_parent_idle_ms": "public message.complete to first parent session.active_list idle reply",
              "next_writable_ms": "submit to streaming, isolated ack of actual fresh prompt; completion and store checked",
              "observation_cost": "public idle query and client/RPC scheduling delay the write probe",
              "ipc_window": "UTF-8 JSONL including LF, turn.start through terminal, in/out relative to dashboard",
              "model_bytes": "HTTP entity bytes including SSE framing where used; excludes HTTP headers",
              "cpu_window": "before primary submit through parent idle after the write probe; cold child starts at zero",
              "quantiles": "nearest rank: sorted[ceil(p*n)-1]; successful matched pairs only for deltas",
              "omissions": {
                  "model_ms": "no sender-side clock around each provider request in both hosts",
                  "human_wait_ms": "no human interaction in this scenario",
                  "round_wait_ms": "no native-process clock at first call write and final result receipt",
                  "queue_ms/persist_ms/serialize_ms": "no disjoint timing boundaries in both implementations",
                  "turn_peak_rss_mib": "Linux VmHWM is a process-lifetime peak; endpoints are sampled once each",
                  "primary_only_cpu_ms": "resource sampling waits until after the fresh write probe to preserve its timing",
                  "refusal/interruption/unknown_effect": "not injected; generic failures are not classified as these",
                  "python_tool_ipc": "Python executes this tool in its own host; public tool events use RPC",
              }}
    (root / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    return all(row["status"] == "success" for row in rows)


def _failure_site(exc):
    import traceback
    last = traceback.extract_tb(exc.__traceback__)[-1]
    return f"{Path(last.filename).name}:{last.lineno}:{last.name}"


def experiment(blocks, pairs):
    from psycopg.conninfo import conninfo_to_dict

    options = conninfo_to_dict(os.environ.get("LINA_TEST_PG_DSN", ""))
    if (options.get("host") not in {"127.0.0.1", "::1"} or "service" in options
            or options.get("hostaddr", options["host"]) not in {"127.0.0.1", "::1"}):
        pytest.fail("LINA_TEST_PG_DSN must name the parent's disposable loopback test cluster")
    root = Path(mkdtemp(prefix="bridge-", dir=os.environ["SCRATCH"]))
    print(f"Results: {root}", flush=True)
    with patch("hermes_time.now", session_noon):
        assert run(root, blocks, pairs, PROCESS_STORE.app_dsn()), f"Failed benchmark arms in {root}/arms.jsonl"
