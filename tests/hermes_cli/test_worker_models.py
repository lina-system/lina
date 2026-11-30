"""The model profile of a ``lina worker`` run (lina#35): chosen per run, defaulting from the mode in config, overridable
with ``--model``, recorded with the run; a command runner gets provider, model id and thinking level apart through its
``model_args``."""

import json

import pytest

from hermes_cli.worker import models, serve
from hermes_cli.worker.hub import Hub
from hermes_cli.worker.runners.base import RunnerError
from tests.hermes_cli import _worker_fakes as fakes

WORKER = {"models": {"aliases": {"planner": {"provider": "proxy", "id": "vendor/plan-model", "thinking": "medium"},
                                 "builder": {"provider": "proxy", "id": "build-model", "thinking": "high"}},
                     "defaults": {"research": "planner", "ulw": "builder"}}}


def test_the_mode_picks_the_default_and_model_overrides_it():
    assert models.for_run("research", None, WORKER).as_dict() == {
        "provider": "proxy", "id": "vendor/plan-model", "thinking": "medium", "alias": "planner",
        "source": "mode:research"}
    assert models.for_run("mass", None, WORKER) is None
    assert models.for_run("research", "builder", WORKER).alias == "builder"
    raw = models.for_run("ulw", "other/vendor/model-x:xhigh", WORKER)
    assert (raw.provider, raw.id, raw.thinking, raw.source) == ("other", "vendor/model-x", "xhigh", "--model")
    assert models.for_run("ulw", "proxy/vendor/plan-model", WORKER).alias == "planner"
    with pytest.raises(RunnerError):
        models.for_run("ulw", "no-provider", WORKER)


def _command_lane(tmp_path, monkeypatch, defaults: str):
    base, fake = tmp_path / "lina", tmp_path / "fake"
    argv = fakes.install_fake_cli(fake)
    monkeypatch.setenv("FAKE_CLI_LOG", str(fake / "cli.jsonl"))
    spec = {"type": "command", "argv": argv, "access": "workspace-write",
            "model_args": ["--provider", "{provider}", "--model", "{id}", "--thinking", "{thinking}"]}
    fakes.write_config(base, f"fakecli: {json.dumps(spec)}\n", extra=defaults)
    launcher = fakes.ThreadLauncher().install(monkeypatch)
    serve.serve_once(base / "worker")
    return base / "worker", fake, launcher


def test_a_run_starts_with_the_mode_default_and_records_it(tmp_path, monkeypatch):
    root, fake, launcher = _command_lane(tmp_path, monkeypatch, "  models:\n    aliases:\n      planner: {provider: "
                                         "proxy, id: vendor/plan-model, thinking: medium}\n"
                                         "    defaults: {research: planner}\n")
    lines: list[str] = []
    hub = Hub(root, out=lines.append)
    hub.submit({"briefs": [fakes.brief(tmp_path, "look it up")], "mode": "research", "topic": "m", "bot": "sion",
                "runner": "fakecli", "wait": None})
    task_id = lines[0].split()[0]
    assert "model planner" in lines[0]
    serve.serve_once(root)
    fakes.until(lambda: "done:1" in fakes.notified(hub.store.load(task_id)), what="the run ended")
    launcher.join()
    calls = [json.loads(line) for line in (fake / "cli.jsonl").read_text().splitlines()]
    assert len(calls) == 1
    assert calls[0]["argv"][-6:] == ["--provider", "proxy", "--model", "vendor/plan-model", "--thinking", "medium"]
    assert calls[0]["prompt"].startswith("ulw research look it up")
    manifest = fakes.as_json(hub.store.out_dir(hub.store.load(task_id)) / "manifest.json")
    assert manifest["model"]["alias"] == "planner" and manifest["model"]["source"] == "mode:research"
