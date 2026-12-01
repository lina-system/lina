"""The seats of a runner block (lina#1017): one CLI run in several set-ups, each a lead model at an effort with its
worker models and the files that set it up in the CLI's own home. Claude Code has two (``pm/lina-deps.json``
``runners.claude.seats``): ``opus`` (the default, ``default_seat``) and ``fable``; the issue's tool label picks one.

```json
"seats": {"opus": {"lead": "claude/claude-opus-5-5", "effort": "medium", "workers": [...],
                   "settings": "profiles/opus.json", "files": ["profiles/opus.json", "agents/...", "CLAUDE.md"]}},
"default_seat": "opus"
```

The files' contents live in the repository under ``pm/claude-seats/``; each is written to the same relative path in
Claude Code's home (``$CLAUDE_CONFIG_DIR``, else ``~/.claude``). ``lina runners install`` and the daily runner sync's
care of a device (``lina_runner_probe.tend``) write them and put back one that was changed or removed. A run on a
seat starts the CLI with ``--settings <home>/<settings>``. A device is not ready for a seat whose files are missing
or whose magpie does not list the seat's lead model; the runner row says which seat and why.
"""

from __future__ import annotations

import os
from pathlib import Path, PurePosixPath

from hermes_cli import lina_deps

SOURCE = lina_deps.PIN_FILE.parent / "claude-seats"


class SeatError(ValueError):
    pass


def home() -> Path:
    """Claude Code's home on this device: where it reads ``settings.json``, ``agents/`` and ``CLAUDE.md``."""
    configured = os.environ.get("CLAUDE_CONFIG_DIR", "").strip()
    return Path(configured).expanduser() if configured else Path.home() / ".claude"


def _relative(path: str) -> PurePosixPath:
    rel = PurePosixPath(path)
    if rel.is_absolute() or not rel.parts or ".." in rel.parts:
        raise SeatError(f"seat file {path!r} is not a path inside the CLI's home")
    return rel


def files(runner) -> list[str]:
    """Every file any seat of *runner* needs, once each."""
    return sorted({path for seat in runner.seats.values() for path in seat.get("files") or ()})


def seat_of(runner, name: str | None) -> str:
    """The seat a run takes: *name*, else the block's default; refused for a block without that seat."""
    if not runner.seats:
        raise SeatError(f"runner {runner.name} has no seats")
    seat = name or runner.default_seat
    if seat not in runner.seats:
        raise SeatError(f"runner {runner.name} has no seat {seat!r} (seats: {', '.join(runner.seats)})")
    return seat


def args(runner, seat: str) -> list[str]:
    """What the CLI is started with on *seat*: its settings file in the CLI's home."""
    settings = runner.seats[seat_of(runner, seat)]["settings"]
    return ["--settings", str(home() / _relative(settings))]


def put_back(runner, *, source: Path = SOURCE) -> list[str]:
    """Write every seat file of *runner* whose copy in the CLI's home is missing or differs from the repository's;
    returns the ones written. Each lands whole (a temporary file renamed over it)."""
    written = []
    for path in files(runner):
        rel = _relative(path)
        want = (source / rel).read_bytes()
        dest = home() / rel
        try:
            if dest.read_bytes() == want:
                continue
        except OSError:
            pass
        dest.parent.mkdir(parents=True, exist_ok=True)
        tmp = dest.with_name(f".{dest.name}.{os.getpid()}.tmp")
        tmp.write_bytes(want)
        os.replace(tmp, dest)
        written.append(path)
    return written


def _shown(path: Path) -> str:
    return f"~/{path.relative_to(Path.home())}" if path.is_relative_to(Path.home()) else str(path)


def why_not(runner, seat: str, listed: list[str] | None) -> str | None:
    """Why this device cannot run *seat*, or None: a missing file, else a lead model its magpie does not list
    (*listed*: the canonical names its magpie lists, None when it gave no list)."""
    spec = runner.seats[seat]
    missing = [home() / _relative(path) for path in spec.get("files") or () if not (home() / _relative(path)).is_file()]
    if missing:
        return "missing " + ", ".join(_shown(path) for path in missing)
    if listed is None:
        return "magpie gave no model list"
    if spec.get("lead") not in listed:
        return f"magpie does not list {spec.get('lead')}"
    return None


def listed(root: Path) -> list[str] | None:
    """The model names this device's magpie lists, canonical (``lina_magpie_nodes.names``)."""
    from hermes_cli import lina_magpie_nodes
    from hermes_cli.worker import proxy, settings
    return lina_magpie_nodes.names(proxy.of(settings.section(root)))


def readiness(root: Path, runner) -> dict[str, dict]:
    """``{seat: {ready, why}}`` for every seat of *runner*; ``{}`` for a block without seats."""
    if not runner.seats:
        return {}
    names = listed(root)
    found = {seat: why_not(runner, seat, names) for seat in runner.seats}
    return {seat: {"ready": why is None, "why": why} for seat, why in found.items()}


def pin_for(name: str, spec: dict):
    """The pin that serves runner *name* as *spec*, the spec the run is built from, starts it; None when none does.
    The spec, not this side's own list: a node runs a runner the hub alone defines from the hub's spec."""
    from hermes_cli import lina_runners
    return lina_runners.serving(name, spec)
