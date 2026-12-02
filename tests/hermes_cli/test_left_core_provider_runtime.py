"""The ``LEFT_CORE`` notice queue: a notice kept for a home reaches exactly one claimant, also when an
append races a claim.

Real files under a temp ``HERMES_HOME``.
"""

from __future__ import annotations

from pathlib import Path

import hermes_cli.left_core_migration as lcm


def _copilot_home(tmp_path: Path, monkeypatch, config: str = "model:\n  provider: copilot\n") -> Path:
    home = tmp_path / "home"
    home.mkdir()
    (home / "config.yaml").write_text(config, encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(home))
    return home


def test_an_append_racing_a_claim_is_delivered_not_lost(tmp_path, monkeypatch):
    """A writer that opened the notice file before a claimant took it: its line still reaches a claimant."""
    import builtins
    import threading
    home = _copilot_home(tmp_path, monkeypatch)
    lcm._queue_notice(home, "first")
    opened, go = threading.Event(), threading.Event()

    def held_open(*args, **kwargs):  # the writer has its handle and stalls before writing
        handle = builtins.open(*args, **kwargs)
        opened.set()
        go.wait(10)
        return handle
    monkeypatch.setattr(lcm, "open", held_open, raising=False)
    writer = threading.Thread(target=lcm._queue_notice, args=(home, "second"))
    writer.start()
    assert opened.wait(10)
    claimed: list[str] = []
    claimant = threading.Thread(target=lambda: claimed.extend(lcm._claim_notices(home)))
    claimant.start()
    claimant.join(0.5)  # a claim that can run now (no lock) finishes here, before the writer writes
    go.set()
    writer.join(10)
    claimant.join(10)
    assert sorted(claimed + lcm._claim_notices(home)) == ["first", "second"]
