"""Plugin hooks observe the same turn on the Python and Rust compute hosts (lina#919)."""

from __future__ import annotations

import json
import threading
from collections.abc import Callable
from pathlib import Path

import pytest

from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway._turn_host_parity_support import MODEL_KEY, SID, Reply, gateway, loopback_model
from tests.tui_gateway.test_rust_host_rollback import FIXTURE_SECRETS, home, rust_binary, store_dsn, workdir
from tests.tui_gateway.test_turn_host_parity import _config, _event, _host_frame, _host_pid, _submit

__all__ = ["home", "rust_binary", "store_dsn", "workdir"]

pytestmark = pytest.mark.platforms("linux")


def _install_recorder(home: Path, *hooks: str) -> None:
    plugin = home / "bundled" / "hook-recorder"
    plugin.mkdir(parents=True)
    (plugin / "plugin.yaml").write_text(
        'name: hook-recorder\nversion: "0.1.0"\ndescription: Hook recorder fixture\n',
        encoding="utf-8",
    )
    (plugin / "__init__.py").write_text(
        "import json\n"
        "import os\n"
        "from functools import partial\n"
        "from pathlib import Path\n\n"
        "def register(ctx):\n"
        f"    for hook in {hooks!r}:\n"
        "        ctx.register_hook(hook, partial(record, hook))\n\n"
        "def record(hook, **kwargs):\n"
        '    call = {key: kwargs.get(key) for key in ("turn_id", "completed", "failed", "interrupted")}\n'
        '    call["pid"] = os.getpid()\n'
        '    with (Path(__file__).parents[2] / "hook-calls.jsonl").open("a", encoding="utf-8") as log:\n'
        '        log.write(json.dumps({"hook": hook, **call}) + "\\n")\n',
        encoding="utf-8",
    )
    path = home / "config.yaml"
    config = json.loads(path.read_text(encoding="utf-8"))
    config["plugins"] = {"enabled": ["hook-recorder"]}
    path.write_text(json.dumps(config), encoding="utf-8")


def _session_hooks(home: Path, workspace: Path, binary: Path, implementation: str, reply: Reply) -> dict:
    """Run one turn, close the session, and summarize what the plugin saw."""
    home.mkdir()
    # A failing reply is repeated to outlast every retry the host makes.
    with loopback_model((reply,) * (8 if reply.status != 200 else 1)) as model:
        _config(home, workspace, model.url, implementation)
        _install_recorder(home, "on_session_start", "on_session_end")
        # A named custom provider is "switched" on the first turn, which prebuilds the prompt and
        # skips on_session_start on both hosts. A bare one lets the hook fire.
        path = home / "config.yaml"
        config = json.loads(path.read_text(encoding="utf-8"))
        config["model"] |= {"provider": "custom", "base_url": model.url, "api_key": MODEL_KEY}
        del config["custom_providers"]
        path.write_text(json.dumps(config), encoding="utf-8")
        try:
            with gateway(home, binary, {"HERMES_BUNDLED_PLUGINS": str(home / "bundled")},
                         PROCESS_STORE.app_dsn(), FIXTURE_SECRETS) as client:
                gateway_pid = client.process.pid
                client.rpc("session.create", cwd=str(workspace))
                _submit(client, "Reply to this.")
                _host_pid(home, implementation, binary)
                if reply.gate is not None:
                    model.wait_for_requests(1)
                    assert client.rpc("session.interrupt", session_id=SID)["status"] == "interrupted"
                status = _event(client, "message.complete")["payload"]["status"]
                if reply.gate is not None:
                    reply.gate.set()
                _host_frame(client, "turn.end", "turn.error")
                client.rpc("session.close", session_id=SID)
        finally:
            PROCESS_STORE.reset()
        assert not model.errors, model.errors
    calls = [json.loads(line) for line in (home / "hook-calls.jsonl").read_text(encoding="utf-8").splitlines()]
    ends = [call for call in calls if call["hook"] == "on_session_end"]
    return {
        "status": status,
        "starts": sum(call["hook"] == "on_session_start" for call in calls),
        "turn_ends": [(c["completed"], c["failed"], c["interrupted"]) for c in ends if c["turn_id"]],
        # A Python compute child may also fire a close call while it shuts down; that race is
        # outside this comparison, so count only the gateway's own session close.
        "closes": sum(not c["turn_id"] and c["pid"] == gateway_pid for c in ends),
    }


@pytest.mark.parametrize(
    "reply,status", [
        (lambda: Reply(text="Done."), "complete"), (lambda: Reply(status=500), "error"),
        (lambda: Reply(text="Too late.", gate=threading.Event()), "interrupted"),
    ],
    ids=["success", "model_500", "interrupted"],
)
def test_session_hooks_fire_equally_on_both_hosts(
    workdir: Path, rust_binary: Path, store_dsn: str, reply: Callable[[], Reply], status: str,
) -> None:
    observed = {
        implementation: _session_hooks(workdir / implementation, workdir, rust_binary, implementation, reply())
        for implementation in ("python", "rust")
    }
    expected = observed["python"]
    assert expected["status"] == status, observed
    assert observed["rust"]["status"] == status, observed
    # An unloaded plugin would make both sides equally silent.
    assert expected["starts"] and expected["closes"] == 1, observed
    for key in ("starts", "turn_ends", "closes"):
        assert observed["rust"][key] == expected[key], (key, observed)


@pytest.mark.parametrize("hook", ["on_interim_message", "api_request_error", "pre_verify"])
def test_turn_loop_hook_keeps_the_turn_on_python(
    workdir: Path, home: Path, rust_binary: Path, store_dsn: str, hook: str,
) -> None:
    with loopback_model((Reply(text="Done."),)) as model:
        _config(home, workdir, model.url, "rust")
        _install_recorder(home, hook)
        with gateway(home, rust_binary, {"HERMES_BUNDLED_PLUGINS": str(home / "bundled")}, store_dsn,
                     FIXTURE_SECRETS) as client:
            client.rpc("session.create", cwd=str(workdir))
            submission = client.rpc("prompt.submit", session_id=SID, text="Reply to this.")
            assert _event(client, "message.complete")["payload"]["status"] == "complete"
            assert not (home / "state" / f"dashboard-rust-host-{SID}.json").exists()
            if submission.get("turn_isolation"):
                _host_pid(home, "python", rust_binary)
                _host_frame(client, "turn.end")
        assert not model.errors, model.errors
