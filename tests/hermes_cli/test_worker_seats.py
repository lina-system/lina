"""A Claude Code run on a seat (lina#1017): ``lina worker submit --seat`` takes a seat, the hub picks the Opus-led
one when none is named, the device starts the CLI with that seat's settings, and the run's record names the seat.
The device is this machine with a fake ``claude`` that records its arguments; magpie and its model list are fakes."""

from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

import pytest

from hermes_cli import lina_runner_seats, lina_runners
from hermes_cli.worker import device, record, serve
from hermes_cli.worker.hub import Hub, HubError
from hermes_cli.worker.runners.base import Task
from tests.hermes_cli import _worker_fakes as fakes

pytestmark = pytest.mark.platforms("posix")

LEADS = ["claude/claude-fable-5-2", "claude/claude-haiku-5-5", "claude/claude-opus-5-5", "claude/claude-sonnet-5-5"]


@pytest.fixture
def lane(tmp_path, monkeypatch):
    base, fake = tmp_path / "lina", tmp_path / "fake"
    argv = fakes.install_fake_cli(fake)
    monkeypatch.setenv("FAKE_CLI_LOG", str(fake / "cli.jsonl"))
    runner = f"claude: {json.dumps({'type': 'command', 'argv': argv, 'access': 'workspace-write'})}"
    fakes.write_config(base, runner + "\n")
    config = base / "config.yaml"  # the same CLI once more as a runner without seats
    text = config.read_text(encoding="utf-8")
    line = next(each for each in text.splitlines() if each.strip() == runner)
    config.write_text(text.replace(line, f"{line}\n{line.replace('claude:', 'fakecli:')}"), encoding="utf-8")
    monkeypatch.setattr(device, "proxy_check", lambda worker_root: {"url": "u", "health": 200, "models": 4})
    monkeypatch.setattr(lina_runner_seats, "listed", lambda root: LEADS)
    lina_runner_seats.put_back(lina_runners.pins()["claude"])
    launcher = fakes.ThreadLauncher().install(monkeypatch)
    root = base / "worker"
    serve.serve_once(root)
    yield {"root": root, "hub": Hub(root, out=lambda *_: None), "tmp": tmp_path, "log": fake / "cli.jsonl"}
    launcher.join()


def _submit(lane, **opts) -> dict:
    before = _ran(lane)
    lane["hub"].submit({"briefs": [fakes.brief(lane["tmp"], "SCENARIO:done one")], "mode": "ulw", "topic": "seat",
                        "bot": "tester", "runner": "claude", "wait": None, "host": None, **opts})
    job = lane["hub"].store.all()[-1]
    serve.serve_once(lane["root"])  # the device serves the request: the run starts
    fakes.until(lambda: _ran(lane) > before, what="the fake claude ran")
    return job


def _ran(lane) -> int:
    return len(lane["log"].read_text().splitlines()) if lane["log"].is_file() else 0


def _last_argv(lane) -> list[str]:
    return json.loads(lane["log"].read_text().splitlines()[-1])["argv"]


def _settings(seat: str) -> list[str]:
    return ["--settings", str(lina_runner_seats.home() / "profiles" / f"{seat}.json")]


def test_a_submitted_run_starts_the_cli_with_its_seat_s_settings_and_the_opus_seat_by_default(lane):
    _submit(lane, seat="fable")
    assert _last_argv(lane) == _settings("fable")

    _submit(lane)
    assert _last_argv(lane) == _settings("opus")


def test_the_run_s_record_names_the_seat_it_ran_on(lane):
    job = _submit(lane, seat="fable")

    assert job["seat"] == "fable"
    (submitted,) = [r for r in lane["hub"].store.receipts_of(job["id"]) if r["kind"] == "submitted"]
    assert submitted["seat"] == "fable"
    assert record.record(lane["root"], job["id"], time.time())["seat"] == "fable"


def test_a_node_whose_hello_does_not_take_seats_gets_no_seated_run(lane, monkeypatch):
    """A node from before seats would ignore ``runner_spec.seat`` and start the CLI without the seat's settings."""
    from hermes_cli.worker import protocol
    real = protocol.hello

    def old_hello(worker_root):
        found = real(worker_root)
        found["capabilities"].pop(protocol.SEATS)
        return found

    monkeypatch.setattr(protocol, "hello", old_hello)
    lane["hub"].submit({"briefs": [fakes.brief(lane["tmp"], "SCENARIO:done one")], "mode": "ulw", "topic": "seat",
                        "bot": "tester", "runner": "claude", "wait": None, "host": None, "seat": "fable"})
    serve.serve_once(lane["root"])

    (job,) = lane["hub"].store.all()
    assert (job["state"], job["host"]) == ("queued", None) and _ran(lane) == 0


def test_a_seat_the_runner_does_not_have_is_refused_at_submit(lane):
    with pytest.raises(HubError, match=r"^runner claude has no seat 'large' \(seats: opus, fable\)$"):
        _submit(lane, seat="large")
    with pytest.raises(HubError, match=r"^runner fakecli has no seats$"):
        _submit(lane, runner="fakecli", seat="fable")
    assert lane["hub"].store.all() == []


def test_a_node_without_the_hub_s_alias_runs_the_seat_from_the_hub_s_spec(tmp_path, monkeypatch):
    """The hub names a Claude Code runner ``research``; the node lists no such entry and builds it from the hub's
    spec, so the seat's pin comes from that spec's command."""
    bin_dir, ran = tmp_path / "bin", tmp_path / "argv.json"
    bin_dir.mkdir()
    claude = bin_dir / "claude"
    claude.write_text(f"#!{sys.executable}\nimport json, sys\nsys.stdin.read()\n"
                      f"open({str(ran)!r}, 'w').write(json.dumps(sys.argv[1:]))\n", encoding="utf-8")
    claude.chmod(0o755)
    monkeypatch.setenv("PATH", os.pathsep.join([str(bin_dir), os.environ.get("PATH", "")]))
    monkeypatch.setattr(device, "proxy_check", lambda worker_root: {"url": "u", "health": 200, "models": 4})
    monkeypatch.setattr(lina_runner_seats, "listed", lambda root: LEADS)
    lina_runner_seats.put_back(lina_runners.pins()["claude"])
    base = tmp_path / "node"
    base.mkdir()
    (base / "config.yaml").write_text("worker:\n  min_free_gb: 0\n  runners: {}\n", encoding="utf-8")
    spec = {"type": "command", "argv": ["claude", "-p"], "access": "workspace-write", "seat": "fable"}

    probed = device.probe(base / "worker", runner_name="research", hub_spec=spec)
    task = Task("OT-ALIAS01", base / "worker" / "tasks" / "OT-ALIAS01", {})
    task.work.mkdir(parents=True)
    device.runner_for(base / "worker", task, {"runner": "research", "runner_spec": spec}).start(task, "do it", None)

    assert (probed["ready"], probed.get("why")) == (True, None)
    fakes.until(ran.is_file, what="the fake claude ran")
    assert json.loads(ran.read_text(encoding="utf-8")) == ["-p", *_settings("fable")]
