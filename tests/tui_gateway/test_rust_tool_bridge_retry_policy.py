"""The Rust pipe can settle a retry-policy request during a blocked tool read."""

import json
from collections.abc import Iterator
from pathlib import Path
from subprocess import Popen
from typing import Final

import pytest

from tests.tui_gateway import _rust_tool_bridge_faults as faults
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Json, Reply, loopback_model
from tests.tui_gateway.test_rust_tool_bridge_parity import script
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
MODULE: Final = "tests.tui_gateway.test_rust_tool_bridge_retry_policy"
REPLAY_ID: Final = "retry-during-bridged-read"
RETRY_AFTER: Final = 0.05


def install_surface() -> None:
    """Hold the real read and replay a native retry request on the same reader."""
    faults.install_surface()

    from tui_gateway.host_supervisor import HostSupervisor
    from tui_gateway.rust_host_supervisor import RustHostSupervisor

    home = Path.home()
    stdout_lines = RustHostSupervisor._stdout_lines
    send_frame = HostSupervisor._send_frame

    def replay_retry(host: RustHostSupervisor, proc: Popen[str]) -> Iterator[str]:
        retry: Json | None = None
        for line in stdout_lines(host, proc):
            frame = json.loads(line)
            if frame["type"] == "model.retry":
                retry = frame
            yield line
            if frame["type"] == "tool.call" and retry is not None:
                wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="bridged read entered its gate")
                replay = json.dumps({**retry, "request_id": REPLAY_ID})
                retry = None
                yield replay

    def observe_ack(host: HostSupervisor, frame: Json) -> None:
        send_frame(host, frame)
        if frame["type"] == "model.retry.ack" and frame["request_id"] == REPLAY_ID:
            receipt = home / "retry-ack.pending"
            receipt.write_text(json.dumps(frame), encoding="utf-8")
            receipt.replace(home / "retry-ack.json")

    RustHostSupervisor._stdout_lines = replay_retry
    HostSupervisor._send_frame = observe_ack


def test_native_retry_decision_is_sent_while_bridged_read_is_blocked(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = faults._config

    def allow_retry(home: Path, workspace: Path, url: str, impl: str) -> None:
        config(home, workspace, url, impl)
        path = home / "config.yaml"
        settings = json.loads(path.read_text(encoding="utf-8"))
        settings["agent"]["api_max_retries"] = 2
        path.write_text(json.dumps(settings), encoding="utf-8")

    monkeypatch.setattr(faults, "MODULE", MODULE)
    monkeypatch.setattr(faults, "_config", allow_retry)
    replies = (
        Reply(status=429, retry_after=str(RETRY_AFTER)),
        Reply(calls=script("single_read")),
        Reply(text=faults.ANSWER),
    )
    with loopback_model(replies) as model, faults.fault_dashboard(tmp_path, model, "blocked_read") as ws:
        home = tmp_path / "home"
        faults.submit(ws, "Read the synthetic workspace after the model retry.")
        wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="bridged read entered its gate")

        ack_path = home / "retry-ack.json"
        wait_until(ack_path.is_file, timeout=5, what="native retry acknowledgement before releasing the read")
        ack = json.loads(ack_path.read_text(encoding="utf-8"))
        assert (ack["sid"], ack["retry_delay_s"]) == (SID, RETRY_AFTER)
        assert not (home / "read-returned").exists()

        (home / "release").touch()
        final = ws.finish()
        assert (final["status"], final["text"]) == ("complete", faults.ANSWER)
        assert len(model.requests) == len(replies) and not model.errors


if __name__ == "__main__":
    faults.dashboard._serve()
