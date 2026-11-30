"""The end notice names the rule that ended a run (lina#404): the ``via`` of the run's recorded wait result."""

import json

from hermes_cli.worker import notice


def test_end_notice_names_the_rule_that_ended_the_run(tmp_path):
    (tmp_path / "manifest.json").write_text(json.dumps({"run": 1, "wait": {
        "outcome": "frozen_done", "via": "frozen streaming after report"}}))
    job = {"id": "OT-FROZEN", "bot": "agent", "topic": "t", "runner": "claude", "delivery": "ok"}
    text = notice.body(job, "done", "1", tmp_path, {})
    assert "Ended by: frozen streaming after report" in text.splitlines()[1]
