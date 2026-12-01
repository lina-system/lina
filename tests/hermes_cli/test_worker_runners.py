"""The runner contract of ``lina worker`` (lina#35), run through the real hub and device code over the local
transport with a ``command`` runner registered from config only (a fake CLI).

Each test drives one task through its lifecycle: start → question → answer → settle → result → follow-up → stop,
and the endings stalled, done_empty and review (``## 다음에 알아야 할 것`` missing). A run is the same
``device.run_task`` the run process executes, started on a thread instead of its own process.
"""

import json

import pytest

from hermes_cli.worker import device, serve
from hermes_cli.worker.hub import Hub, HubError
from tests.hermes_cli import _worker_fakes as fakes

class Lane:
    """A command runner on a worker root with one local device."""

    def __init__(self, tmp_path, monkeypatch, *, hard: float | None = None):
        self.tmp = tmp_path
        self.base = tmp_path / "lina"
        self.root = self.base / "worker"
        self.fake = tmp_path / "fake"
        argv = fakes.install_fake_cli(self.fake)
        monkeypatch.setenv("FAKE_CLI_LOG", str(self.fake / "cli.jsonl"))
        runners = f"fakecli: {json.dumps({'type': 'command', 'argv': argv, 'access': 'workspace-write'})}\n"
        self.runners_yaml = runners
        self.hard = hard
        fakes.write_config(self.base, runners, hard=hard)
        self.runner = "fakecli"
        self.launcher = fakes.ThreadLauncher().install(monkeypatch)
        self.lines: list[str] = []
        self.hub = Hub(self.root, out=self.lines.append)
        serve.serve_once(self.root)

    def stall_grace(self, seconds: float) -> None:
        fakes.write_config(self.base, self.runners_yaml, stall=seconds, hard=self.hard)

    def submit(self, first: str) -> str:
        """Submit a brief whose fake CLI does *first* (``question`` asks, ``running`` hangs)."""
        token = {"question": "ask", "running": "hang"}.get(first, first)
        brief = fakes.brief(self.tmp, f"Write out/ok.txt. SCENARIO:{token}")
        assert self.hub.submit({"briefs": [brief], "mode": "ulw", "topic": "contract", "bot": "sion",
                                "runner": self.runner, "wait": None}) == 0
        task_id = self.lines[0].split()[0]
        serve.serve_once(self.root)
        return task_id

    def job(self, task_id: str) -> dict:
        return self.hub.store.load(task_id)

    def ended(self, task_id: str, run: int) -> str:
        """The ending state the hub recorded for run *run* (the device reported it)."""
        return fakes.until(lambda: next((m.split(":")[0] for m in fakes.notified(self.job(task_id))
                                         if m.endswith(f":{run}") and not m.startswith("question")), None),
                           what=f"{task_id} run {run} reported")

    def task_dir(self, task_id: str):
        return self.root / "tasks" / task_id


@pytest.fixture
def lane(tmp_path, monkeypatch):
    built = Lane(tmp_path, monkeypatch)
    yield built
    built.launcher.join()


def test_start_question_answer_settle_result_follow_up(lane):
    task_id = lane.submit("question")
    fakes.until(lambda: lane.hub.transport(lane.job(task_id)).call(["human", task_id]).json().get("open"),
                what="the run waits on a person")

    assert lane.hub.send(task_id, "blue") == 0
    assert "answered the question of run 1" in lane.lines[-1]
    assert lane.ended(task_id, 1) == "done"

    job = lane.job(task_id)
    out = lane.hub.store.out_dir(job)
    assert job["delivery"] == "ok" and (out / "out" / "ok.txt").read_text() == "ok\n"
    manifest = fakes.as_json(out / "manifest.json")
    assert manifest["next_notes"] == 1 and set(manifest["files"]) >= {"report.md", "out/ok.txt", "final.md"}
    assert (out / "final.md").read_text().strip()
    lane.launcher.join()  # The done state precedes delivery of the end notice.
    notices = list(lane.hub.store.notices.glob(f"{task_id}-done-1-*.md"))
    assert len(notices) == 1 and "lina worker accept" in notices[0].read_text()

    assert lane.hub.send(task_id, "SCENARIO:done also add a line") == 0
    assert "started run 2" in lane.lines[-1]
    serve.serve_once(lane.root)
    assert lane.ended(task_id, 2) == "done"
    assert (lane.task_dir(task_id) / "prompt.2").read_text().startswith("ulw ")
    # The job's ``notified`` marker is saved before the notice goes out and its ``notified`` receipt is written
    # (Hub._notify_locked), so ``ended`` can return while the device's thread is still delivering run 2's
    # notice: wait for that receipt instead of reading the receipts once.
    fakes.until(lambda: [r["kind"] for r in lane.hub.store.receipts_of(task_id)].count("notified") == 2,
                what=f"{task_id} run 2 notice sent")
    kinds = [r["kind"] for r in lane.hub.store.receipts_of(task_id)]
    assert kinds.count("notified") == 2 and "follow_up" in kinds and "answer" in kinds


def test_an_answer_no_path_takes_closes_the_run_and_goes_to_the_next(lane, monkeypatch):
    """The hub saw the question open, but before the person's answer reached the device the question was consumed and
    run 1 ended on its own: the command runner refuses the answer (``no_question``), run 1's own end stands, recorded
    once (no second end for it), and the answer opens run 2."""
    real_answer = device.answer

    def answer_after_the_run_ended(worker_root, task_id, text):
        (device.task_of(worker_root, task_id).work / "question.md").unlink()
        fakes.until(lambda: "done_empty:1" in fakes.notified(lane.job(task_id)), what="run 1 ended on its own")
        return real_answer(worker_root, task_id, text)

    monkeypatch.setattr(device, "answer", answer_after_the_run_ended)
    task_id = lane.submit("question")
    fakes.until(lambda: lane.hub.transport(lane.job(task_id)).call(["human", task_id]).json().get("open"),
                what="the run waits on a person")

    assert lane.hub.send(task_id, "green") == 0
    assert "started run 2" in lane.lines[-1]
    answers = [r for r in lane.hub.store.receipts_of(task_id) if r["kind"] == "answer"]
    assert [r["response"]["reason"] for r in answers] == ["no_question"]
    assert [mark for mark in fakes.notified(lane.job(task_id)) if mark.endswith(":1")] == ["done_empty:1"]
    assert not list(lane.hub.store.notices.glob(f"{task_id}-stalled-1-*"))
    serve.serve_once(lane.root)
    fakes.until(lambda: "done:2" in fakes.notified(lane.job(task_id)), what="run 2 ended")
    lane.launcher.join()
    prompts = [json.loads(line)["prompt"] for line in (lane.fake / "cli.jsonl").read_text().splitlines()]
    assert len(prompts) == 2 and "Answer to the earlier question: green" in prompts[-1]


def test_stop_ends_a_running_task_as_cancelled(lane):
    task_id = lane.submit("running")
    fakes.until(lambda: (lane.task_dir(task_id) / "handle.json").exists(), what="the runner started")
    fakes.until(lambda: lane.hub.meta(lane.job(task_id)).get("alive"), what="the run is live")
    assert lane.hub.cancel(task_id, "not needed") == 0
    assert lane.ended(task_id, 1) == "cancelled"
    assert (lane.task_dir(task_id) / "state").read_text().strip() == "cancelled"
    assert "not needed" in lane.job(task_id)["notice"]


def test_a_follow_up_into_a_live_run_is_refused_by_the_command_runner(lane):
    task_id = lane.submit("running")
    fakes.until(lambda: (lane.task_dir(task_id) / "handle.json").exists(), what="the runner started")
    with pytest.raises(HubError, match="no channel into a running turn"):
        lane.hub.send(task_id, "also check the docs")
    lane.hub.cancel(task_id, "done with the check")
    assert lane.ended(task_id, 1) == "cancelled"


@pytest.mark.parametrize(("first", "ending"), [("hang", "stalled"), ("empty", "done_empty"), ("nonotes", "review")])
def test_endings(lane, first, ending):
    lane.stall_grace(1.5)
    task_id = lane.submit(first)
    assert lane.ended(task_id, 1) == ending
    notice = lane.job(task_id)["notice"]
    assert {"stalled": "no answer", "done_empty": "nothing delivered", "review": "needs review"}[ending] in notice


def test_the_command_runner_reports_a_failed_cli(tmp_path, monkeypatch):
    lane = Lane(tmp_path, monkeypatch)
    task_id = lane.submit("fail")
    assert lane.ended(task_id, 1) == "failed"
    assert "environment" in lane.job(task_id)["notice"]
    lane.launcher.join()
