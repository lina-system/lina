"""The aux-task-defaults rule (scripts/code_health/aux_task_defaults.py) on sample source text: a
``call_llm`` task with a default block passes, one without is reported at its call site."""

from scripts.code_health.aux_task_defaults import findings

KNOWN = {"title_generation"}


def test_a_task_with_a_default_block_passes():
    src = 'from agent.auxiliary_client import call_llm\n\ndef title():\n    return call_llm(task="title_generation")\n'
    assert findings({("agent", "title"): src}, KNOWN) == []


def test_a_task_without_a_default_block_is_reported_at_its_call_site():
    src = 'from agent.auxiliary_client import call_llm\n\ndef estimate():\n    return call_llm(task="estimator")\n'
    assert findings({("plugins", "estimate"): src}, KNOWN) == [
        "plugins/estimate.py:4: call_llm task 'estimator' has no auxiliary.estimator block"
        " in hermes_cli/config_defaults.py"]


def test_a_task_forwarded_through_a_helper_as_an_imported_constant_is_reported():
    helper = "def run_oneshot(user_input, task='title_generation'):\n    return call_llm(task=task)\n"
    caller = ("from agent.helper import run_oneshot\nfrom agent.names import SIDE\n\n"
              "def ask(q):\n    return run_oneshot(q, task=SIDE)\n")
    sources = {("agent", "helper"): helper, ("agent", "names"): 'SIDE = "side_question"\n', ("agent", "ask"): caller}
    assert findings(sources, KNOWN) == [
        "agent/ask.py:5: call_llm task 'side_question' has no auxiliary.side_question block"
        " in hermes_cli/config_defaults.py"]
