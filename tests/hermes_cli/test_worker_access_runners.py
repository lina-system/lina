"""Runner access contracts for #220, without a real agent, daemon or credentials."""

import json
from pathlib import Path
import subprocess
import sys
from typing import Literal, assert_never

import pytest

from hermes_cli.lina_work_settings import ACCESS
from hermes_cli.worker.runners.base import Handle, RunnerError, Task
from hermes_cli.worker.runners.command import CommandRunner


@pytest.fixture
def task(tmp_path: Path) -> Task:
    task = Task("access-contract", tmp_path / "task")
    task.work.mkdir(parents=True)
    return task


@pytest.mark.parametrize("mode", ACCESS)
def test_command_honours_only_declared_access(mode):
    # Given a CLI with no selectable access flags.
    runner = CommandRunner("cli", {"argv": ["true"], "access": mode})
    # When its capabilities are queried.
    supported = {value: runner.honours(value)[0] for value in (*ACCESS, "invalid")}
    # Then only the declared mode is supported.
    assert supported == {value: value == mode for value in (*ACCESS, "invalid")}


def test_command_without_access_contract_refuses_before_launch(task):
    # Given a legacy CLI configuration.
    runner = CommandRunner("cli", {"argv": ["true"]})
    # When starting with the default access.
    with pytest.raises(RunnerError):
        runner.start(task, "work", None)
    # Then no input or handle was published.
    assert not list(task.dir.glob("input.*"))
    assert not task.path("handle.json").exists()


@pytest.mark.parametrize("mapping", [{"full": "--unsafe"}, {"invalid": []}, {"full": [1]}, []])
def test_command_rejects_malformed_access_args(mapping):
    # Given an invalid access mapping, when building the runner, then it refuses.
    with pytest.raises(RunnerError):
        CommandRunner("cli", {"argv": ["true"], "access_args": mapping})


@pytest.fixture
def command(task, monkeypatch):
    log = task.path("argv.jsonl")
    script = 'import json,sys; open(sys.argv[1], "a").write(json.dumps(sys.argv[2:])+"\\n")'
    runner = CommandRunner("cli", {
        "argv": [sys.executable, "-c", script, str(log), "start"],
        "follow_up_argv": [sys.executable, "-c", script, str(log), "continue"],
        "access_args": {mode: ["--sandbox", mode] for mode in ACCESS},
        "env": {"HOME": str(task.dir)},
    })
    processes = []
    popen = subprocess.Popen

    def capture(*args, **kwargs):
        proc = popen(*args, **kwargs)
        processes.append(proc)
        return proc

    monkeypatch.setattr("hermes_cli.worker.runners.command.subprocess.Popen", capture)
    yield runner, processes, log
    for proc in processes:
        proc.communicate(timeout=10)


@pytest.mark.parametrize("mode", ACCESS)
@pytest.mark.parametrize("action", ["start", "follow_up", "answer"])
def test_command_appends_access_flags_on_every_launch(
    task, command, mode, action: Literal["start", "follow_up", "answer"],
):
    # Given a saved mode and a CLI whose argv is observable.
    runner, processes, log = command
    handle = Handle(task, 1, {"access": mode})
    handle.save()
    task.path("exit.1.1").write_text("0")
    (task.work / "question.md").write_text("Which colour?")
    # When launching through one of the three entry points.
    match action:
        case "start":
            runner.start(task, "work", None, mode)
        case "follow_up":
            runner.follow_up(Handle.load(task), "more", run=3)
        case "answer":
            runner.answer(Handle.load(task), "blue")
        case unreachable:
            assert_never(unreachable)
    processes[-1].communicate(timeout=10)
    # Then the mode reaches the real child and survives handle reload.
    assert json.loads(log.read_text())[-2:] == ["--sandbox", mode]
    assert Handle.load(task).data["access"] == mode


@pytest.mark.parametrize("requested", ["workspace-write", "full", "invalid"])
def test_follow_up_rejects_access_change_before_any_side_effect(task, command, requested):
    # Given a persisted read-only handle with a live command PID.
    runner = command[0]
    handle = Handle(task, 1, {"access": "read-only", "pid": 1, "ref": "ses-fake-1"})
    handle.save()
    before = set(task.dir.iterdir())
    # When a continuation asks for a different mode.
    with pytest.raises(RunnerError):
        runner.follow_up(Handle.load(task), "more", access=requested)
    # Then the session receives nothing and retains its recorded mode.
    assert set(task.dir.iterdir()) == before
    assert Handle.load(task).data["access"] == "read-only"


@pytest.mark.parametrize("recorded", [None, "invalid"])
def test_unrecorded_access_refuses_continuation(task, command, recorded):
    # Given a legacy or corrupt handle, when continuing, then no access is guessed.
    runner = command[0]
    handle = Handle(task, 1, {"ref": "ses-fake-1", "access": recorded})
    with pytest.raises(RunnerError, match="recorded access"):
        runner.follow_up(handle, "more")


def test_follow_up_records_explicit_downgrade(task, command):
    # Given a workspace session, when narrowed, then the next run records read-only.
    runner = command[0]
    handle = Handle(task, 1, {"access": "workspace-write", "ref": "ses-fake-1"})
    _, new = runner.follow_up(handle, "more", run=2, access="read-only")
    assert new.data["access"] == Handle.load(task).data["access"] == "read-only"
