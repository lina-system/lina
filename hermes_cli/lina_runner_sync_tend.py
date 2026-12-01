"""The daily runner sync's care of each followed block after the move and the follow (lina#531), on the hub first:

1. **route**: the block's route source is checked on the hub; when it differs it is applied there and the hub probes
   the runner once with a real task before any node applies it. A check that fails, an apply that fails or a probe
   that fails after the apply holds the runner (``kind: route``), as any other failure does (#238);
2. **probe**: the hub probes the runner (unless step 1 just did), then every reachable node that runs it is asked
   through ``runner-probe`` to apply what the hub did and to probe it. A node with a run holding a slot,
   or without the verb yet, is probed on a later day.

Every probe result lands in the device's ``runner-probes.json``, which readiness shows (``lina_runner_probe``).

Before all of it, a block the hub's settings declare (``worker.runners.<name>.install``) that the hub has no copy of
yet is installed at its pin (``install_declared``): adding a tool is one block of settings, and the daily run installs,
moves, probes and lists it. A built-in block the hub lacks stays ``hub prepare needed`` (#238): nobody asked for it.

The hub's own copy of a block with seats gets its seat files put back here, each node's in ``runner-probe``
(``lina_runner_seats``, lina#1017).
"""

from __future__ import annotations

import json

from hermes_cli import lina_runner_probe, lina_runner_routes, lina_runner_seats, lina_runners
from hermes_cli import lina_runner_sync_state as state

NODE_TIMEOUT_S = 900


def probe(run, pin: lina_runners.RunnerPin) -> dict:
    env = run.env
    return lina_runner_probe.probe(run.root, pin, run=env.run, popen=env.popen, clock=env.clock)


def route(run, name: str, pin: lina_runners.RunnerPin, rec: dict) -> tuple[dict | None, bool]:
    """The route step on the hub: (the hub's probe when it ran one, whether the nodes apply the route too)."""
    checked = lina_runner_routes.check(run.root, pin, run=run.env.run)
    if checked is None:
        return None, False
    code, output = checked
    if code == lina_runner_routes.IN_STEP:
        rec["route"] = {"state": "in step"}
        return None, False
    if code != lina_runner_routes.CHANGES:
        last = (output.strip().splitlines() or ["no output"])[-1][:160]
        rec["route"] = {"state": "failed", "reason": f"check exit {code}: {last}"}
        run.hold(name, "hub", pin.version, f"route check exit {code}: {last}", "route")
        return None, False
    applied = lina_runner_routes.apply(run.root, pin, run=run.env.run)
    if applied != 0:
        rec["route"] = {"state": "failed", "reason": f"apply exit {applied}"}
        run.hold(name, "hub", pin.version, f"route apply exit {applied}", "route")
        return None, False
    probed = probe(run, pin)
    if probed["state"] != "done":
        rec["route"] = {"state": "failed", "reason": f"probe after apply: {probed['why']}"}
        run.hold(name, "hub", pin.version, f"route applied but the probe failed: {probed['why']}", "route")
        return probed, False
    rec["route"] = {"state": "applied"}
    run.event(f"{name} hub: route applied after a passing probe", alert=False)
    return probed, True


def nodes(run, name: str, asks: dict, rec: dict) -> None:
    results = rec.setdefault("probes", {})
    payload = json.dumps({"runners": {name: asks}}).encode()
    for node in run.nodes:
        row = node.rows.get(name) if node.reachable else None
        if row is None or row.get("installed") is None:
            continue
        if lina_runner_probe.VERB not in node.verbs:
            results[node.name] = {"state": "update", "why": f"the node has no `{lina_runner_probe.VERB}` verb yet"}
            continue
        if node.running:
            results[node.name] = {"state": "busy", "why": f"{node.running} run(s) on the node; next day"}
            continue
        reply = node.call([lina_runner_probe.VERB], payload, NODE_TIMEOUT_S)
        got = (reply.json().get("results") or {}).get(name) or \
            {"state": "failed", "why": reply.json().get("reason") or (reply.err or "").strip()[-200:]
             or f"exit {reply.code}"}
        results[node.name] = got
        if got.get("state") == "failed":
            run.event(f"{name} on {node.name}: probe failed: {got.get('why')}")


def install_declared(run, name: str, pin: lina_runners.RunnerPin, rec: dict) -> bool:
    """Install a settings-declared block the hub has no copy of; False when that failed (the runner is held)."""
    if run.plan or name not in lina_runners.config_blocks(run.root) or \
            lina_runners.current_version(run.root, pin) is not None:
        return True
    said: list[str] = []
    try:
        lina_runners.install_pin(run.root, pin, fetch=run.env.fetch, run=run.env.run, out=said.append)
    except lina_runners.DepsError as exc:
        rec["install"] = {"state": "failed", "reason": str(exc)}
        run.hold(name, "hub", pin.version, f"install: {exc}", "install")
        return False
    rec["install"] = {"state": "installed", "version": pin.version}
    run.event(f"{name} hub {pin.version}: installed from its settings block", alert=False)
    return True


def tend(run, name: str, pin: lina_runners.RunnerPin, rec: dict) -> None:
    """Steps 1-2 for one runner; nothing on a plan, and nothing for a runner the hub has no copy of."""
    if run.plan or lina_runners.current_version(run.root, pin) is None:
        return
    if written := lina_runner_seats.put_back(pin):
        rec["seats"] = {"put_back": written}
    asks = {}
    hub_probe, apply_route = route(run, name, pin, rec)
    if state.held(run.root, name, "hub"):
        rec["probes"] = {"hub": hub_probe}
        return
    if apply_route:
        asks["route"] = True
    hub_probe = hub_probe or probe(run, pin)
    rec["probes"] = {"hub": hub_probe}
    if hub_probe["state"] != "done":
        run.event(f"{name} hub: probe failed: {hub_probe['why']}")
    nodes(run, name, asks, rec)
