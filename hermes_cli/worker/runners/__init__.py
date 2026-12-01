"""Runner registry: ``worker.runners`` in config names each runner and its type; claude is there when nothing is.

```yaml
worker:
  default_runner: claude
  runners:
    codex:  {type: command, argv: [codex, exec, --full-auto, "-"]}
    claude: {type: acp, flavor: claude, argv: [claude-agent-acp]}
```

A configured runner of the built-in's name replaces it. A new coding agent needs a config entry only: ``command`` runs
any CLI that reads its prompt on stdin.
"""

from __future__ import annotations

import copy
from pathlib import Path

from hermes_cli.worker.runners.base import RunnerError
from hermes_cli.worker.runners.acp import AcpRunner
from hermes_cli.worker.runners.command import CommandRunner

TYPES = {"command": CommandRunner, "acp": AcpRunner}
DEFAULT = "claude"
# The built-in honours read-only and workspace-write only: full access needs a configured runner, so no bypass flag
# ships by default.
BUILT_IN = {
    "claude": {
        "type": "command",
        "argv": ["claude", "-p"],
        "follow_up_argv": ["claude", "-p", "--continue"],
        "model_args": ["--model", "{id}"],
        "access_args": {
            "read-only": ["--permission-mode", "plan"],
            "workspace-write": ["--permission-mode", "acceptEdits"],
        },
    },
}
REMOVED = "omo"


def removed(fix: str) -> str:
    """The one line a config still naming the removed runner gets, with *fix* saying what to do with that key."""
    return f"{REMOVED} was removed (lina#973): {fix}"


def specs(worker: dict) -> dict[str, dict]:
    configured = worker.get("runners") if isinstance(worker.get("runners"), dict) else {}
    table = copy.deepcopy(BUILT_IN)
    table.update({str(name): spec for name, spec in configured.items() if isinstance(spec, dict)})
    return table


def spec_for(worker: dict, name: str, hub_spec: dict | None = None) -> dict | None:
    """The spec a node builds runner *name* from, for a run and for its probe alike: the node's own entry of that name
    (its local paths), else the hub's *hub_spec*, else the built-in; None when neither side defines it. The model
    is always the hub's (lina#257): a node entry without ``model_args`` takes the hub's, so the job's model reaches
    the CLI. So is the seat (lina#1017): the hub's ``seat`` adds that seat's settings to both argvs."""
    configured = worker.get("runners") if isinstance(worker.get("runners"), dict) else {}
    hub_spec = hub_spec or {}
    spec = configured.get(name) or hub_spec or specs(worker).get(name)
    if spec and spec is not hub_spec and not spec.get("model_args") and hub_spec.get("model_args"):
        spec = {**spec, "model_args": hub_spec["model_args"]}
    if spec and hub_spec.get("seat"):
        spec = seated(worker, name, spec, hub_spec["seat"])
    return spec or None


def seated(worker: dict, name: str, spec: dict, seat: str) -> dict:
    """*spec* started on *seat* of the pin that serves runner *name*."""
    from hermes_cli import lina_runner_seats
    pin = lina_runner_seats.pin_for(worker, name)
    try:
        if pin is None:
            raise lina_runner_seats.SeatError(f"runner {name} has no seats")
        extra = lina_runner_seats.args(pin, seat)
    except lina_runner_seats.SeatError as exc:
        raise RunnerError(str(exc)) from exc
    argv = list(spec.get("argv") or [])
    return {**spec, "argv": [*argv, *extra], "follow_up_argv": [*(spec.get("follow_up_argv") or argv), *extra]}


def default_name(worker: dict) -> str:
    return str(worker.get("default_runner") or DEFAULT)


def build(name: str, spec: dict, limits: dict | None = None, root: Path | None = None):
    kind = spec.get("type")
    if kind == REMOVED:
        raise RunnerError(f"runner {name}: " + removed("delete it from worker.runners"))
    if kind not in TYPES:
        raise RunnerError(f"runner {name}: unknown type {kind!r} (known: {', '.join(TYPES)})")
    return TYPES[kind](name, spec, limits, root)


def get(name: str, worker: dict, limits: dict | None = None, root: Path | None = None):
    table = specs(worker)
    if name not in table:
        raise RunnerError(f"no runner {name!r} (configured: {', '.join(table)})")
    return build(name, table[name], limits, root)
