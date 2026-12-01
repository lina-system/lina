"""Fakes for ``lina worker`` (lina#35): a worker root with a local device and a fake CLI for a command runner.

* The fake CLI reads its prompt on stdin and acts on the ``SCENARIO:<name>`` it finds there: ``done`` writes
  ``out/ok.txt`` and a report with notes, ``nonotes`` a report without notes, ``ask`` a question, ``fail`` a failed
  sign-in, ``hang`` a stall, ``chat`` a line every second; any other name writes nothing. Each call is logged to
  ``$FAKE_CLI_LOG``.
"""

from __future__ import annotations

import json
import sys
import textwrap
import threading
from pathlib import Path

from hermes_cli.worker import device
from tests.waiting import wait_until

REPORT_WITH_NOTES = "# report\n\n## 만든 것\n- out/ok.txt\n\n## 다음에 알아야 할 것\n- the fake agent needs no network\n"
REPORT_WITHOUT_NOTES = "# report\n\n## 만든 것\n- out/ok.txt\n"

FAKE_CLI = '''import json, os, re, sys, time
text = sys.stdin.read()
with open(os.environ["FAKE_CLI_LOG"], "a") as fh:
    fh.write(json.dumps({{"argv": sys.argv[1:], "prompt": text[:120]}}) + "\\n")
found = re.search(r"SCENARIO:(\\w+)", text)
mode = "done" if "Answer to your question" in text else (found.group(1) if found else "done")
if mode == "ask":
    open("question.md", "w").write("Which colour should ok.txt say?\\n")
elif mode in ("done", "nonotes"):
    os.makedirs("out", exist_ok=True)
    open(os.path.join("out", "ok.txt"), "w").write("ok\\n")
    open("report.md", "w").write({with_notes!r} if mode == "done" else {without!r})
    print("fake cli final answer")
elif mode == "fail":
    print("401 not authenticated", file=sys.stderr)
    sys.exit(3)
elif mode == "hang":
    time.sleep(120)
elif mode == "chat":
    while True:
        print("tick", flush=True)
        time.sleep(1)
'''


def write_config(base: Path, runners_yaml: str, extra: str = "", stall: float = 30,
                 hard: float | None = None) -> None:
    base.mkdir(parents=True, exist_ok=True)
    # A test that must place on the local node lifts both floors: the bid refuses a node under min_free_mem_gb too.
    hard_line = f"hard_timeout_s: {hard}\n          " if hard is not None else ""
    (base / "config.yaml").write_text(textwrap.dedent(f"""\
        devices:
          workers:
            here: {{host: local, cap: 2}}
        worker:
          poll_s: 0.05
          stall_grace_s: {stall}
          {hard_line}answered_grace_s: 0.2
          min_free_gb: 0
          min_free_mem_gb: 0
          runners:
        {textwrap.indent(textwrap.dedent(runners_yaml), "    ")}
        """) + extra, encoding="utf-8")


def install_fake_cli(fake: Path) -> list[str]:
    fake.mkdir(parents=True, exist_ok=True)
    cli = fake / "fake_cli.py"
    cli.write_text(FAKE_CLI.format(with_notes=REPORT_WITH_NOTES, without=REPORT_WITHOUT_NOTES), encoding="utf-8")
    return [sys.executable, str(cli)]


def until(predicate, timeout: float = 20.0, what: str = "condition"):
    return wait_until(predicate, timeout=timeout, what=what)


class ThreadLauncher:
    """``device.launch`` replaced by a thread running the same ``run_task`` the real run process runs; a run is
    alive while its thread is (``device.alive``)."""

    def __init__(self):
        self.threads: dict[tuple[str, int], threading.Thread] = {}

    def __call__(self, worker_root: Path, task, run: int) -> None:
        thread = threading.Thread(target=device.run_task, args=(worker_root, task.id, run), daemon=True)
        self.threads[(task.id, run)] = thread
        thread.start()

    def is_alive(self, task, run: int) -> bool:
        thread = self.threads.get((task.id, run))
        return bool(thread and thread.is_alive())

    def install(self, monkeypatch) -> ThreadLauncher:
        monkeypatch.setattr(device, "launch", self)
        monkeypatch.setattr(device, "alive", self.is_alive)
        return self

    def join(self, timeout: float = 20.0) -> None:
        for thread in self.threads.values():
            thread.join(timeout)
        assert not any(t.is_alive() for t in self.threads.values()), "a run thread did not end"


def brief(tmp: Path, text: str, name: str = "brief.md") -> str:
    path = tmp / name
    path.write_text(text, encoding="utf-8")
    return str(path)


def as_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def notified(job: dict) -> list[str]:
    """The ends the hub recorded on *job*, each as ``<end state or event>:<run>`` (``done:1``, ``question:1``)."""
    return [f"{entry.get('end_state') or entry['event']}:{entry['run']}" for entry in job.get("notified") or []]
