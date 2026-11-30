"""The aux-task-defaults rule (scripts/code_health/aux_task_defaults.py) on sample source text: a
``call_llm`` task with a default block passes, one without is reported at its call site."""

import pytest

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


def _one(body: str):
    return findings({("agent", "site"): "from agent.auxiliary_client import call_llm\n\n" + body}, KNOWN)


def test_a_task_in_an_inline_unpacked_dict_is_resolved():
    assert _one('def f():\n    return call_llm(**{"task": "new_task"}, messages=[])\n') == [
        "agent/site.py:4: call_llm task 'new_task' has no auxiliary.new_task block in hermes_cli/config_defaults.py"]


@pytest.mark.parametrize("body", [
    "def f(make):\n    return call_llm(**make(), messages=[])\n",            # mapping the rule cannot see
    "def f(extra):\n    return call_llm(**{**extra}, messages=[])\n",         # ** inside the display
    "def f(args):\n    return call_llm(*args, messages=[])\n",                # task may be positional
    'def f():\n    kw = {"messages": []}\n    kw["task"] = pick()\n    return call_llm(**kw)\n',  # set later
])
def test_an_unpacking_that_may_hide_the_task_is_reported(body):
    assert len(found := _one(body)) == 1 and "cannot resolve the call_llm task name" in found[0]


def test_a_call_with_no_task_passes():
    assert _one('def f():\n    kw = {"messages": []}\n    return call_llm(**kw), call_llm(messages=[])\n') == []


def test_a_task_built_by_a_helper_of_the_module_is_resolved():
    body = ('def _kwargs(m):\n    return {"task": "vision_x", "messages": m}\n\n'
            "def f(m):\n    kw = _kwargs(m)\n    return call_llm(**kw)\n")
    assert _one(body) == [
        "agent/site.py:8: call_llm task 'vision_x' has no auxiliary.vision_x block in hermes_cli/config_defaults.py"]


def test_a_dynamic_task_needs_a_waiver_with_a_reason():
    call = "def f(kw):\n    return call_llm(task=kw['task'])"
    assert len(_one(call + "\n")) == 1
    assert len(_one(call + "  # aux-task: dynamic\n")) == 1
    assert _one(call + "  # aux-task: dynamic -- the plugin's own task, checked upstream\n") == []
