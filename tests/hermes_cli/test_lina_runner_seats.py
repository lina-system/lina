"""Claude Code's two seats on a device (lina#1017): the claude block carries both, their files come from the
repository, install and the daily sync write them into Claude Code's home and put back one that was changed or
removed, and a device that lacks a seat's files or whose magpie does not list the seat's lead model is not ready for
that seat, which the runner row, the device list and the bid probe say. Claude Code's home is the test's own
(``tests/hermes_cli/conftest.py``)."""

from __future__ import annotations

import dataclasses
import json
import textwrap
from pathlib import Path

import pytest

from hermes_cli import lina_devices, lina_runner_probe, lina_runner_seats, lina_runners
from hermes_cli.worker import device
from tests.hermes_cli.test_lina_runners import _install, world  # world: the fake-install fixture

REAL = lina_runners.pins(moved=False)["claude"]
OPUS_ONLY = ["claude/claude-haiku-5-5", "claude/claude-opus-5-5", "claude/claude-sonnet-5-5"]


def _home() -> Path:
    return lina_runner_seats.home()


def _alias(model: str) -> str:
    return model.split("/")[-1].split("-")[1]  # claude/claude-opus-5-5 -> opus


def _matches_repository(runner) -> bool:
    return all((_home() / path).read_bytes() == (lina_runner_seats.SOURCE / path).read_bytes()
               for path in lina_runner_seats.files(runner))


@pytest.fixture
def seated(request):
    """The fake-install world whose claude block has the repository's seats."""
    found = request.getfixturevalue("world")
    found["table"]["claude"] = dataclasses.replace(found["table"]["claude"], seats=REAL.seats,
                                                   default_seat=REAL.default_seat)
    return found


def test_the_claude_block_carries_both_seats_and_their_files_are_in_the_repository():
    opus, fable = REAL.seats["opus"], REAL.seats["fable"]

    assert set(REAL.seats) == {"opus", "fable"} and REAL.default_seat == "opus"
    assert (_alias(opus["lead"]), _alias(fable["lead"])) == ("opus", "fable")
    assert opus["lead"] in fable["workers"], "the Opus-led seat's lead works for the Fable-led seat"
    assert opus["lead"] not in opus["workers"] and fable["lead"] not in fable["workers"]
    for name, seat in REAL.seats.items():
        assert seat["effort"] and seat["workers"], name
        assert seat["settings"] in seat["files"]
        assert all((lina_runner_seats.SOURCE / path).is_file() for path in seat["files"]), name
        profile = json.loads((lina_runner_seats.SOURCE / seat["settings"]).read_text(encoding="utf-8"))
        assert (profile["model"], profile["effortLevel"]) == (_alias(seat["lead"]), seat["effort"]), \
            f"the {name} seat starts its lead at its effort"
        assert profile["env"]["CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL"] == _alias(seat["workers"][0])


def test_install_writes_the_seat_files_into_claude_code_s_home(seated):
    assert _install(seated, "claude") == 0

    assert lina_runner_seats.files(REAL) and _matches_repository(REAL)


def test_the_daily_sync_puts_back_a_removed_or_changed_seat_file(tmp_path):
    worker_root = tmp_path / "lina" / "worker"
    worker_root.mkdir(parents=True)
    lina_runner_probe.apply(worker_root, {"runners": {"claude": {}}})  # a new node: every file is written
    assert _matches_repository(REAL)
    (_home() / "agents" / "opus-worker.md").unlink()
    (_home() / "profiles" / "fable.json").write_text("{}\n", encoding="utf-8")

    reply = lina_runner_probe.apply(worker_root, {"runners": {"claude": {}}})

    assert reply["results"]["claude"]["seats"] == {"put_back": ["agents/opus-worker.md", "profiles/fable.json"]}
    assert _matches_repository(REAL)
    again = lina_runner_probe.apply(worker_root, {"runners": {"claude": {}}})
    assert "seats" not in again["results"]["claude"], "files in step are left alone"


def test_a_node_is_not_ready_for_a_seat_whose_files_are_missing_or_whose_lead_magpie_does_not_list(seated,
                                                                                                    monkeypatch):
    listed = list(OPUS_ONLY)
    monkeypatch.setattr(lina_runner_seats, "listed", lambda root: listed)
    _install(seated, "claude")

    row = lina_runners.row(seated["root"], seated["table"]["claude"])
    assert row["seats"] == {"opus": {"ready": True, "why": None},
                            "fable": {"ready": False, "why": "magpie does not list claude/claude-fable-5-2"}}

    (_home() / "profiles" / "opus.json").unlink()
    listed.append("claude/claude-fable-5-2")
    row = lina_runners.row(seated["root"], seated["table"]["claude"])
    assert row["seats"]["opus"] == {"ready": False, "why": f"missing {_home() / 'profiles' / 'opus.json'}"}
    assert row["seats"]["fable"] == {"ready": True, "why": None}


def test_the_bid_probe_refuses_a_node_not_ready_for_the_job_s_seat(tmp_path, monkeypatch):
    root = tmp_path / "lina"
    root.mkdir()
    (root / "config.yaml").write_text("worker:\n  runners:\n    claude: {type: command, argv: [sh]}\n", encoding="utf-8")
    monkeypatch.setattr(device, "proxy_check", lambda worker_root: {"url": "u", "health": 200, "models": 3})
    monkeypatch.setattr(lina_runner_seats, "listed", lambda base: OPUS_ONLY)
    lina_runner_seats.put_back(REAL)

    opus = device.probe(root / "worker", runner_name="claude", hub_spec={"type": "command", "seat": "opus"})
    fable = device.probe(root / "worker", runner_name="claude", hub_spec={"type": "command", "seat": "fable"})

    assert opus["ready"] is True
    assert (fable["ready"], fable["why"]) == (False, "runner claude: seat fable: magpie does not list "
                                                     "claude/claude-fable-5-2")


def test_the_device_list_says_which_seat_is_not_ready_and_why(tmp_path, monkeypatch):
    root = tmp_path / "lina"
    root.mkdir()
    (root / "config.yaml").write_text(textwrap.dedent("""\
        devices:
          workers:
            build-a: {host: build-a}
        """), encoding="utf-8")
    claude = {"name": "claude", "type": "command", "pin": "claude", "pinned": "2.0.0", "installed": "2.0.0",
              "sign_in": "magpie", "sign_in_by": "magpie", "ready": True, "why": None,
              "seats": {"opus": {"ready": True, "why": None},
                        "fable": {"ready": False, "why": "missing ~/.claude/profiles/fable.json"}}}
    monkeypatch.setattr(lina_devices, "probe",
                        lambda dev, root, runner: {"ssh": True, "serve": True, "free_gb": 80, "running": 0})
    monkeypatch.setattr(lina_devices, "runner_status", lambda dev, root: [claude])

    text: list[str] = []
    lina_devices.list_devices(root, out=text.append)

    line = next(line for line in text if line.strip().startswith("claude"))
    assert line.endswith("ready · seat opus ready · seat fable not ready: missing ~/.claude/profiles/fable.json")
