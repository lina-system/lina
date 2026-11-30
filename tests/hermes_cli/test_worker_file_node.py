"""A file node (lina#229): a device with no LINA on it that the hub reaches over ssh.

Its one runner was removed, so a file node has none: it answers ``hello`` and ``probe`` with its facts, not ready and
with ``NO_RUNNER``, refuses every other verb, and a run named onto it is refused at submit. The fake ssh runs the remote
command under ``/bin/sh`` with HOME in a temporary folder and logs each command it was asked to run.
"""

import json
import os
import textwrap
from pathlib import Path

import pytest

from hermes_cli import lina_devices
from hermes_cli.worker import bidding, runners, settings
from hermes_cli.worker.file_node import NO_RUNNER, FileNodeTransport
from hermes_cli.worker.hub import Hub, HubError
from hermes_cli.worker.settings import Device
from tests.hermes_cli import _worker_fakes as fakes

AGENT = "agent-a"


def _node(tmp_path: Path, monkeypatch) -> dict:
    base, hub_bin, home = tmp_path / "lina", tmp_path / "hub-bin", tmp_path / "node-home"
    for path in (base, hub_bin, home):
        path.mkdir()
    log = tmp_path / "ssh.log"
    ssh = hub_bin / "ssh"
    ssh.write_text(f'#!/bin/sh\nfor last; do :; done\nprintf "%s\\n" "$last" >> "{log}"\n'
                   f'HOME="{home}" exec /bin/sh -c "$last"\n')
    ssh.chmod(0o755)
    monkeypatch.setenv("PATH", f"{hub_bin}{os.pathsep}{os.environ['PATH']}")
    (base / "config.yaml").write_text(textwrap.dedent("""\
        devices:
          workers:
            nas: {host: nas-host, kind: file, deny: ["/volume/backup"], volumes: ["/volume"], root: lina-file-node,
                  model_check: "http://127.0.0.1:10100/healthz", scan_s: 300}
            phone: {host: phone, role: person}
        worker:
          poll_s: 0.05
          min_free_gb: 0
        """), encoding="utf-8")
    root = base / "worker"
    nas = next(dev for dev in settings.devices(base) if dev.name == "nas")
    return {"base": base, "root": root, "nas": nas, "log": log, "tmp": tmp_path}


def _submit(node: dict, host: str, **extra) -> list[str]:
    lines: list[str] = []
    Hub(node["root"], out=lines.append).submit({"briefs": [fakes.brief(node["tmp"], "tidy the scratch share")],
                                                "mode": "ulw", "bot": AGENT, "topic": "files", "wait": None,
                                                "host": host, **extra})
    return lines


def test_hello_and_probe_answer_not_ready_with_no_runner(tmp_path, monkeypatch):
    node = _node(tmp_path, monkeypatch)
    transport = FileNodeTransport(node["nas"], node["root"])

    hello = transport.call(["hello"])
    assert hello.code == 0
    answer = hello.json()
    assert (answer["ready"], answer["why"], answer["kind"], answer["role"]) == (False, NO_RUNNER, "file", "files")
    assert answer["capabilities"] == {"runners": [], "access_modes": [], "verbs": ["hello", "probe"]}
    assert answer["bash"]  # the facts came from the node over ssh

    default = runners.default_name(settings.section(node["base"]))
    probe = transport.call(["probe", "", ""]).json()
    assert (probe["runner"], probe["ready"], probe["why"], probe["kind"]) == (default, False, NO_RUNNER, "file")
    assert probe["running"] == 0 and probe["cores"] >= 1
    assert transport.call(["probe", "", "another"]).json()["runner"] == "another"
    assert "lina-file-node" in node["log"].read_text()


@pytest.mark.parametrize("verb", ["put", "untar", "cancel", "meta", "human", "bundle", "pack", "service"])
def test_every_other_verb_is_refused_with_no_runner_without_asking_the_node(tmp_path, monkeypatch, verb):
    node = _node(tmp_path, monkeypatch)
    reply = FileNodeTransport(node["nas"], node["root"]).call([verb, "OT-1"])
    assert reply.code != 0 and reply.json() == {"action": "error", "reason": NO_RUNNER}
    assert not node["log"].exists()


def test_a_run_named_onto_a_file_node_is_refused_and_nothing_is_queued(tmp_path, monkeypatch):
    node = _node(tmp_path, monkeypatch)
    with pytest.raises(HubError) as refused:
        _submit(node, "nas")
    assert str(refused.value) == f"--host nas: {NO_RUNNER}"
    assert Hub(node["root"]).store.all() == []


def test_lina_devices_lists_a_file_node_as_reachable_and_not_ready(tmp_path, monkeypatch):
    node = _node(tmp_path, monkeypatch)
    lines: list[str] = []
    lina_devices.list_devices(node["base"], as_json=True, out=lines.append)
    (row,) = json.loads(lines[-1])
    assert (row["name"], row["ssh"], row["ready"], row["why"]) == ("nas", True, False, NO_RUNNER)
    lines.clear()
    lina_devices.list_devices(node["base"], out=lines.append)
    shown = next(line for line in lines if line.startswith("nas"))
    assert "ssh ok" in shown and shown.endswith(f"not ready: {NO_RUNNER}")


def test_a_file_node_takes_work_only_by_name_and_never_with_a_repository(tmp_path, monkeypatch):
    node = _node(tmp_path, monkeypatch)
    with pytest.raises(HubError, match="a file node takes no repository work"):
        _submit(node, "nas", repo="owner/name")

    ready = {"ready": True, "serve": True, "running": 0, "cores": 4, "load": 0.0, "free_gb": 50, "repo": True}
    files, work = Device("nas", "nas", cap=4, role="files", kind="file"), Device("build", "build", cap=1)
    winner, rows = bidding.choose([files, work], [ready, {**ready, "running": 1}], repo=None)
    assert winner is None and rows[0]["why"] == "only when named with --host"
    assert bidding.choose([files], [ready], repo=None, manual=True)[0] is files
    assert bidding.bid([files], node["root"], repo=None, runner=runners.DEFAULT) == (None, [])


def test_a_person_device_never_takes_work_even_when_named(tmp_path, monkeypatch):
    node = _node(tmp_path, monkeypatch)
    phone = Device("phone", "phone", role="person")
    ready = {"ready": True, "serve": True, "running": 0, "cores": 4, "load": 0.0, "free_gb": 50, "repo": True}
    winner, rows = bidding.choose([phone], [ready], repo=None, manual=True)
    assert winner is None and rows[0]["why"] == "role person: takes no work"
    with pytest.raises(HubError, match="role person: takes no work"):
        _submit(node, "phone")


def test_device_roles_and_the_accepted_file_node_keys_are_read_from_config():
    found = {dev.name: dev for dev in settings.devices(raw={
        "a": {"host": "a"},
        "nas": {"host": "nas", "kind": "file", "deny": ["/v/backup", "@*"], "volumes": ["/v"], "root": "lina-file-node",
                "model_check": "http://127.0.0.1:10100/healthz", "scan_s": 300},
        "p": {"host": "p", "role": "person"}})}
    assert (found["a"].role, found["a"].kind) == ("work", "lina")
    assert (found["nas"].role, found["nas"].kind) == ("files", "file")
    assert found["nas"].model_check == "http://127.0.0.1:10100/healthz"
    assert found["p"].role == "person"
