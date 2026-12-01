"""A Claude Code run on a seat (lina#1017): ``lina worker submit --seat`` takes a seat, the hub picks the Opus-led
one when none is named, the device starts the CLI with that seat's settings, and the run's record names the seat.
The device is this machine with a fake ``claude`` that records its arguments; magpie and its model list are fakes."""

from __future__ import annotations

import json
import time
from pathlib import Path

import pytest

from hermes_cli import lina_runner_seats, lina_runners
from hermes_cli.worker import device, record, serve
from hermes_cli.worker.hub import Hub, HubError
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


def test_a_seat_the_runner_does_not_have_is_refused_at_submit(lane):
    with pytest.raises(HubError, match=r"^runner claude has no seat 'large' \(seats: opus, fable\)$"):
        _submit(lane, seat="large")
    with pytest.raises(HubError, match=r"^runner fakecli has no seats$"):
        _submit(lane, runner="fakecli", seat="fable")
    assert lane["hub"].store.all() == []
