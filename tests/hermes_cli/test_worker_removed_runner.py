"""The omo runner is gone, and nothing quietly brings it back.

- ``lina omo`` is not a command any more: the real entry point refuses it as a usage error.
- With no runner configured, a submitted run starts the built-in Claude Code runner, from the submit through to the
  CLI the device spawns.
- A config that still names omo (as the default, as a runner, in a routing rule, as a device key) is refused with
  one line that says omo was removed and which key to change: by validation, by a settings write and at submit. It is
  never replaced by another runner.
- A job queued for omo before the upgrade ends once as failed on the next tick, and the queue behind it moves on.
- A hub restart and a node reconnect on throwaway roots never run what an earlier version left for omo on the node,
  and never create ``~/.omo`` or ``vendor/omo``.

Every root, account home and executable is a throwaway made here. Regression for #973.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from dataclasses import replace
from pathlib import Path

import pytest

from hermes_cli import lina_runner_seats
from hermes_cli.worker import device, hub as hub_mod, serve, transport
from hermes_cli.worker.hub import Hub, HubError
from hermes_cli.worker.runners.base import Task
from hermes_cli.worker.transport import NegotiatedTransport, Reply
from tests.hermes_cli import _worker_fakes as fakes

pytestmark = pytest.mark.platforms("posix")

REPO = Path(__file__).resolve().parents[2]
CLI = {"kind": "cli", "principal": "tester", "device": "local"}
GONE = "omo was removed (lina#973): "


def _job(hub: Hub, tmp_path: Path, **opts) -> dict:
    brief = Path(fakes.brief(tmp_path, "do it"))
    return hub.make_job(brief, {"bot": "tester", "topic": "t", "mode": "ulw", "inputs": [], **opts}, None)


def _hub(tmp_path: Path, config: str) -> Hub:
    base = tmp_path / "lina"
    base.mkdir()
    (base / "config.yaml").write_text(config, encoding="utf-8")
    return Hub(base / "worker", out=lambda *_: None)


# ---------------------------------------------------------------- the command


def test_lina_omo_is_a_usage_error(tmp_path):
    home = tmp_path / "lina"
    home.mkdir()
    env = {**os.environ, "HERMES_HOME": str(home), "LINA_HOME": str(home)}

    done = subprocess.run([sys.executable, "-m", "hermes_cli.main", "omo"], cwd=REPO, env=env,
                          capture_output=True, text=True, timeout=120, check=False)

    assert done.returncode == 2, done.stdout + done.stderr
    assert "'omo' is not a" in done.stdout + done.stderr


# ---------------------------------------------------------------- the default runner


def _fake_claude(bin_dir: Path, record: Path) -> None:
    """A ``claude`` that records its argv and prompt and writes the report a finished run leaves."""
    bin_dir.mkdir(parents=True)
    claude = bin_dir / "claude"
    claude.write_text(textwrap.dedent(f"""\
        #!{sys.executable}
        import json, sys
        prompt = sys.stdin.read()
        open("report.md", "w").write("# report\\n")
        open({str(record)!r}, "w").write(json.dumps({{"argv": sys.argv[1:], "prompt": prompt}}))
        """), encoding="utf-8")
    claude.chmod(0o755)


def test_with_no_runner_configured_a_submitted_run_starts_claude_code(tmp_path, monkeypatch):
    record = tmp_path / "claude-ran.json"
    _fake_claude(tmp_path / "bin", record)
    monkeypatch.setenv("PATH", os.pathsep.join([str(tmp_path / "bin"), os.environ.get("PATH", "")]))
    hub = _hub(tmp_path, "worker:\n  min_free_gb: 0\n")

    job = _job(hub, tmp_path)

    assert (job["runner"], job["settings"]["runner_source"]) == ("claude", "default")
    root = hub.worker_root
    task = Task("OT-DEFAULT1", root / "tasks" / "OT-DEFAULT1", {})
    task.work.mkdir(parents=True)
    device.runner_for(root, task, job).start(task, "do it", None, job["access"])
    fakes.until(record.is_file, what="the claude CLI ran")
    ran = json.loads(record.read_text(encoding="utf-8"))
    opus = str(lina_runner_seats.home() / "profiles" / "opus.json")  # the default seat (lina#1017)
    assert ran["argv"] == ["-p", "--settings", opus, "--permission-mode", "acceptEdits"]
    assert "do it" in ran["prompt"]


# ---------------------------------------------------------------- a config that still names omo


@pytest.mark.parametrize(("doc", "path", "fix"), [
    ({"worker": {"default_runner": "omo"}}, "worker.default_runner",
     "name another runner here or delete this key (the default is claude)"),
    ({"worker": {"runners": {"omo": {"type": "omo"}}}}, "worker.runners.omo", "delete this runner"),
    ({"worker": {"runners": {"agent": {"type": "omo"}}}}, "worker.runners.agent", "delete this runner"),
    ({"worker": {"runners": {"claude": {"type": "omo"}}}}, "worker.runners.claude", "delete this runner"),
    ({"worker": {"routing": [{"name": "small", "runner": "omo"}]}}, "worker.routing[0].runner",
     "name another runner in this rule or delete the rule"),
    ({"devices": {"workers": {"nas": {"host": "nas", "kind": "file", "omo": "~/.bun/bin/omo"}}}},
     "devices.workers.nas.omo", "delete this key"),
], ids=["default", "runner-name", "runner-type", "built-in-overridden", "routing", "device-key"])
def test_validation_refuses_omo_with_one_line_naming_the_key(doc, path, fix):
    from hermes_cli import lina_work_settings as ws

    errors = ws.validate(doc)

    assert errors == [{"path": path, "message": GONE + fix}]


def test_a_settings_write_naming_omo_is_refused_and_writes_nothing(tmp_path, monkeypatch):
    from hermes_cli import lina_work_settings as ws
    from hermes_cli.lina_work_settings_store import Store

    base = tmp_path / "lina"
    base.mkdir()
    config = base / "config.yaml"
    config.write_text("worker:\n  min_free_gb: 5\n", encoding="utf-8")
    monkeypatch.setenv("LINA_HOME", str(base))
    before = config.read_bytes()

    def edit(doc):
        ws.set_path(doc, "worker.default_runner", "omo")
        return doc

    with pytest.raises(ws.SettingsError) as refused:
        Store(base).apply(edit, CLI)

    assert str(refused.value).startswith("worker.default_runner: " + GONE)
    assert config.read_bytes() == before


@pytest.mark.parametrize(("config", "opts", "line"), [
    ("worker:\n  default_runner: omo\n", {}, r"^worker\.default_runner: omo was removed \(lina#973\): "),
    ("worker:\n  min_free_gb: 0\n", {"runner": "omo"}, r"^--runner: omo was removed \(lina#973\): "),
], ids=["default", "flag"])
def test_a_submit_naming_omo_is_refused_and_never_falls_back_to_another_runner(tmp_path, config, opts, line):
    hub = _hub(tmp_path, config)

    with pytest.raises(HubError, match=line) as refused:
        _job(hub, tmp_path, **opts)

    assert "\n" not in str(refused.value)
    assert hub.store.all() == []


def test_a_job_queued_for_omo_before_the_upgrade_ends_once_and_does_not_hold_the_queue(tmp_path, monkeypatch):
    base, fake = tmp_path / "lina", tmp_path / "fake"
    argv = fakes.install_fake_cli(fake)
    monkeypatch.setenv("FAKE_CLI_LOG", str(fake / "cli.jsonl"))
    fakes.write_config(base, f"fakecli: {json.dumps({'type': 'command', 'argv': argv, 'access': 'workspace-write'})}\n")
    launched: list[tuple[str, int]] = []
    monkeypatch.setattr(device, "launch", lambda root, task, run: launched.append((task.id, run)))
    root = base / "worker"
    serve.serve_once(root)
    hub = Hub(root, out=lambda *_: None)
    (here,) = hub.devices()
    devices = [replace(here, cap=0)]  # every slot full: both submits queue
    monkeypatch.setattr(hub, "devices", lambda: devices)
    for text in ("the old one", "the newer one"):
        hub.submit({"briefs": [fakes.brief(tmp_path, f"SCENARIO:done {text}")], "mode": "ulw", "topic": "q",
                    "bot": "tester", "runner": "fakecli", "wait": None})
    old, newer = (job["id"] for job in hub.store.all())
    with hub.store.edit(old) as stored:  # what the earlier version stored for a job queued for omo
        stored.update(runner="omo", runner_spec={"type": "omo"})
    assert [hub.store.load(each)["state"] for each in (old, newer)] == ["queued", "queued"]
    devices[:] = [here]

    hub.tick()
    hub.tick()

    job = hub.store.load(old)
    assert job["state"] == "failed"
    assert job["placement_error"] == GONE + "submit again with another runner"
    assert fakes.notified(job) == ["failed:0"]
    assert hub.store.load(newer)["state"] == "running" and hub.store.load(newer)["host"] == "here"
    serve.serve_once(root)
    assert launched == [(newer, 1)]


# ---------------------------------------------------------------- a hub restart and a node reconnect


class Node:
    """A node's ``_device`` verbs on its own LINA root, answered in this process as ``lina worker _device`` would."""

    def __init__(self, root: Path):
        self.root = root

    def call(self, verb, stdin=b"", timeout=120):
        code, out = device.dispatch(self.root, verb, stdin)
        return Reply(code, out)


def _leftover_omo(base: Path, ran: Path, omo_home: Path) -> None:
    """What an earlier version left on a node for omo: its shim, its vendored copy, its moved pin and probe result.
    The shim logs every call and makes ``~/.omo`` the way the real daemon does."""
    shim = base / "bin" / "omo"
    shim.parent.mkdir(parents=True)
    shim.write_text(textwrap.dedent(f"""\
        #!{sys.executable}
        import os, sys
        open({str(ran)!r}, "a").write(" ".join(sys.argv[1:]) + "\\n")
        os.makedirs({str(omo_home)!r}, exist_ok=True)
        print('{{"lifecycle": "ready"}}')
        """), encoding="utf-8")
    shim.chmod(0o755)
    package = base / "vendor" / "omo" / "current" / "node_modules" / "omo-ai"
    (package / "bin").mkdir(parents=True)
    (package / "package.json").write_text('{"name": "omo-ai", "version": "5.1.77"}', encoding="utf-8")
    (package / "bin" / "omo.js").write_text("// omo\n", encoding="utf-8")
    (base / "runner-pins.json").write_text(json.dumps({"omo": {"version": "5.1.80", "at": 1.0}}), encoding="utf-8")
    (base / "runner-probes.json").write_text(json.dumps({"omo": {"state": "done", "version": "5.1.80"}}),
                                             encoding="utf-8")


def test_a_hub_restart_and_node_reconnect_run_no_omo_and_install_none(tmp_path, monkeypatch):
    account = tmp_path / "acct"
    account.mkdir()
    monkeypatch.setenv("HOME", str(account))
    monkeypatch.setenv("PATH", os.pathsep.join(["/usr/bin", "/bin"]))
    monkeypatch.setattr(device, "launch", lambda root, task, run: None)
    ran = tmp_path / "omo-ran.log"
    ran.touch()
    hub_base, old_base, fresh_base = tmp_path / "hub", account / ".lina", tmp_path / "fresh"
    for base in (hub_base, old_base, fresh_base):
        base.mkdir()
    (hub_base / "config.yaml").write_text(textwrap.dedent("""\
        devices:
          workers:
            old: {host: old, cap: 1}
            fresh: {host: fresh, cap: 1}
        worker:
          min_free_gb: 0
          min_free_mem_gb: 0
        """), encoding="utf-8")
    for base in (old_base, fresh_base):
        (base / "config.yaml").write_text("worker:\n  min_free_gb: 0\n  min_free_mem_gb: 0\n", encoding="utf-8")
    _leftover_omo(old_base, ran, account / ".omo")
    nodes = {"old": Node(old_base / "worker"), "fresh": Node(fresh_base / "worker")}

    def for_device(dev, worker_root):
        return NegotiatedTransport(nodes[dev.name], dev.name)

    monkeypatch.setattr(transport, "for_device", for_device)
    monkeypatch.setattr(hub_mod, "for_device", for_device)
    from hermes_cli import lina_runner_sync_daily
    daily: list[Path] = []
    monkeypatch.setattr(lina_runner_sync_daily, "maybe_start", daily.append)
    rows: list[str] = []

    for node in nodes.values():  # each node's service comes back
        assert serve.serve(node.root, once=True) == 0
    assert serve.serve(hub_base / "worker", once=True) == 0  # the hub restarts and ticks once
    Hub(hub_base / "worker", out=rows.append).hosts()  # the hub contacts each node: hello, then a probe

    assert daily == [hub_base / "worker"]
    assert [row.split()[0] for row in rows if not row.startswith("queue")] == ["old", "fresh"]
    assert ran.read_text(encoding="utf-8") == ""
    assert not (account / ".omo").exists()
    assert not (fresh_base / "vendor" / "omo").exists() and not (hub_base / "vendor" / "omo").exists()
