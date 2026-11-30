"""The runner sync after the omo runner was removed.

- ``lina runners sync --plan`` on a throwaway root plans the pinned runners, and omo is not among them.
- What an earlier version kept for omo in a LINA home (its moved pin, its probe result, its holds and lag clocks, its
  place in the daily run's retry list) is dropped on the next service start with one log line naming each changed
  file; every other runner's entry stays, and a second start finds nothing to drop.

Nothing reaches the network: every release source is offline. Regression for #973.
"""

from __future__ import annotations

import json
import logging
from pathlib import Path

import pytest

from hermes_cli import lina_deps, lina_runner_sync
from hermes_cli.lina_runner_sync import Env
from hermes_cli.lina_runner_sync_sources import SourceError
from hermes_cli.worker import serve

LOGGER = "hermes_cli.lina_runner_sync_state"


class Offline:
    def text(self, url: str) -> str:
        raise SourceError(f"{url}: offline in this test")

    def file(self, url: str, dest: Path) -> dict:
        raise SourceError(f"{url}: offline in this test")


def test_the_plan_on_a_throwaway_root_lists_no_omo(tmp_path, monkeypatch):
    root = tmp_path / "hub"
    root.mkdir()
    monkeypatch.setattr(lina_deps, "lina_root", lambda: root)
    lines: list[str] = []
    env = Env(http=Offline(), nodes=lambda root: [], fetch=lambda url, dest: pytest.fail(url),
              sign_in=lambda pin: "none", notify=lambda root, text: pytest.fail(text))

    assert lina_runner_sync.sync(root, plan=True, as_json=True, env=env, out=lines.append) == 0

    planned = json.loads(lines[0])["runners"]
    assert "claude" in planned
    assert "omo" not in planned


def _write(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


def _read(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def test_omo_state_left_in_a_lina_home_is_dropped_on_the_next_start_with_one_log_line(tmp_path, caplog):
    base = tmp_path / "lina"
    claude_pin = {"version": "2.1.0", "integrity": "sha512-kept", "at": 2.0}
    claude_probe = {"state": "done", "version": "2.1.0"}
    claude_hold = {"runner": "claude", "node": None, "version": "3.0.0", "error": "major", "kind": "major", "at": 3.0}
    claude_lag = {"since": 4.0, "node_version": "2.0.0", "hub_version": "2.1.0"}
    _write(base / "runner-pins.json", {"omo": {"version": "5.1.80", "at": 1.0}, "claude": claude_pin})
    _write(base / "runner-probes.json", {"omo": {"state": "done", "version": "5.1.80"}, "claude": claude_probe})
    _write(base / "runner-sync" / "holds.json", {
        "holds": [{"runner": "omo", "node": None, "version": "6.0.0", "error": "major", "kind": "major", "at": 1.0},
                  claude_hold],
        "accepted": {"omo": "6", "claude": "3"}})
    _write(base / "runner-sync" / "lag.json", {"box/omo": {"since": 1.0, "node_version": "5.1.0",
                                                           "hub_version": "5.1.80"}, "box/claude": claude_lag})
    _write(base / "runner-sync" / "daily.json", {"retry": True, "busy": ["omo", "claude"], "finished": 5.0})
    files = ["runner-pins.json", "runner-probes.json", "runner-sync/holds.json", "runner-sync/lag.json",
             "runner-sync/daily.json"]

    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert serve.serve(base / "worker", once=True) == 0

    assert _read(base / "runner-pins.json") == {"claude": claude_pin}
    assert _read(base / "runner-probes.json") == {"claude": claude_probe}
    assert _read(base / "runner-sync" / "holds.json") == {"holds": [claude_hold], "accepted": {"claude": "3"}}
    assert _read(base / "runner-sync" / "lag.json") == {"box/claude": claude_lag}
    assert _read(base / "runner-sync" / "daily.json") == {"retry": True, "busy": ["claude"], "finished": 5.0}
    (line,) = [record.getMessage() for record in caplog.records if record.name == LOGGER]
    assert "omo" in line and all(name in line for name in files)

    caplog.clear()
    after = {name: (base / name).read_bytes() for name in files}
    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert serve.serve(base / "worker", once=True) == 0

    assert [record for record in caplog.records if record.name == LOGGER] == []
    assert {name: (base / name).read_bytes() for name in files} == after
