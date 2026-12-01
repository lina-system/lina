"""The aux-task-defaults rule (scripts/code_health/aux_task_defaults.py) on sample source text: each
form it can prove, three forms it must report, and the waiver that names a reported call's tasks."""

import pytest

from scripts.code_health.aux_task_defaults import RUNTIME, TableWaiver, findings

KNOWN = {"title_generation", "vision"}
HEAD = "from agent.auxiliary_client import call_llm\n\n"
NO_BLOCK = "has no auxiliary.new_task block in hermes_cli/config_defaults.py"
UNPROVEN = "cannot prove the call_llm task name"


def _site(body: str, table=None, **modules: str) -> list[str]:
    sources = {("agent", name): text for name, text in modules.items()}
    sources[("agent", "site")] = HEAD + body
    return findings(sources, KNOWN, table or {})


@pytest.mark.parametrize("body,modules", [
    ('def f():\n    return call_llm(task="new_task")\n', {}),                                   # literal
    ('def f():\n    return call_llm("new_task")\n', {}),                                        # positional
    ('TASK = "new_task"\n\ndef f():\n    return call_llm(task=TASK)\n', {}),                     # module constant
    ("from agent.names import T\n\ndef f():\n    return call_llm(task=T)\n", {"names": 'T = "new_task"\n'}),
    ("def ask(q, task='title_generation'):\n    return call_llm(task=task)\n\n"                  # parameter
     "def g():\n    return ask('q', task='new_task')\n", {}),
    ('def f():\n    kw = {"task": "new_task", "messages": []}\n    return call_llm(**kw)\n', {}),  # once-built
    ('def f():\n    kw = dict(task="new_task", messages=[])\n    return call_llm(**kw)\n', {}),
    ('def f():\n    return call_llm(**{"task": "new_task"}, messages=[])\n', {}),               # inline display
])
def test_each_accepted_form_reports_a_task_without_a_block(body, modules):
    found = _site(body, **modules)
    assert len(found) == 1 and NO_BLOCK in found[0], found


def test_a_task_with_a_block_and_a_call_with_no_task_pass():
    body = ('def f():\n    kw = {"messages": []}\n'
            '    return call_llm(task="vision"), call_llm(messages=[]), call_llm(task=None, **kw)\n')
    assert _site(body) == []


@pytest.mark.parametrize("body", [
    'def f(pick):\n    kw = {"messages": []}\n    kw["task"] = pick()\n    return call_llm(**kw)\n',   # mutated
    "def f(make):\n    return call_llm(**make(), messages=[])\n",                                   # unknown **
    'def f(again):\n    kw = {"task": "vision"}\n    kw = again\n    return call_llm(**kw)\n',       # bound twice
])
def test_a_form_the_rule_cannot_prove_is_reported_at_its_call_site(body):
    found = _site(body)
    assert len(found) == 1 and found[0].startswith("agent/site.py:") and UNPROVEN in found[0], found


def test_a_waiver_settles_a_reported_call_and_its_named_tasks_are_checked():
    call = "def f(make):\n    return call_llm(**make())"
    assert _site(call + "  # aux-task: vision, title_generation\n") == []
    assert _site(call + "  # aux-task: vision, new_task\n") == [f"agent/site.py:4: call_llm task 'new_task' {NO_BLOCK}"]


def test_a_runtime_waiver_needs_its_reason():
    call = "def f(make):\n    return call_llm(**make())"
    assert _site(call + "  # aux-task: * -- the request names the task\n") == []
    found = _site(call + "  # aux-task: *\n")
    assert len(found) == 1 and UNPROVEN in found[0], found


UNPROVEN_CALL = "def f(make):\n    return call_llm(**make())\n"


def test_a_table_entry_covers_its_files_unproven_calls_and_checks_their_tasks():
    assert _site(UNPROVEN_CALL, {"agent/site.py": TableWaiver(1, ("vision",))}) == []
    assert _site(UNPROVEN_CALL, {"agent/site.py": TableWaiver(1, (RUNTIME,), "the request names it")}) == []
    assert _site(UNPROVEN_CALL, {"agent/site.py": TableWaiver(1, ("new_task",))}) == [
        f"agent/site.py (WAIVER_TABLE): call_llm task 'new_task' {NO_BLOCK}"]


@pytest.mark.parametrize("entry", [TableWaiver(2, ("vision",)), TableWaiver(1, (RUNTIME,))])
def test_a_table_entry_whose_count_or_reason_is_wrong_is_reported(entry):
    found = _site(UNPROVEN_CALL, {"agent/site.py": entry})
    assert len(found) == 1 and "WAIVER_TABLE lists" in found[0], found
