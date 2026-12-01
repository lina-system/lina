"""A managed worker turn reports an unanswered bridge tool call as outcome unknown instead of replaying it."""
import json
import threading
from types import SimpleNamespace

import pytest

from tests.gateway.test_managed_turn_contract import assignment

BRIDGE_PIN = {'tools': ['read_file', 'write_file']}
FULL_PIN = {'tools': ['read_file', 'write_file', 'terminal']}


@pytest.mark.parametrize('pin, recovered', [(BRIDGE_PIN, True), (FULL_PIN, False), (None, False)])
def test_managed_worker_history_recovers_only_bridge_rounds(tmp_path, monkeypatch, pin, recovered):
    from agent import managed_worker as worker
    from agent.runtime_session_store import RuntimeSessionStore
    from hermes_state import SessionDB
    from hermes_state_runtime import begin_runtime_epoch, mutate_worker_execution, register_worker_execution

    db = SessionDB(tmp_path / 'state.db')
    db.create_session('sid', 'cli')
    if pin is not None:
        db.update_session_tool_names('sid', pin)
    db.append_message('sid', 'user', 'Write the sample.')
    db.append_message('sid', 'assistant', '', finish_reason='tool_calls', tool_calls=[
        {'id': 'write', 'type': 'function', 'function': {'name': 'write_file', 'arguments': '{}'}},
    ])
    epoch = begin_runtime_epoch(db, instance_id='fixture')
    scope = dict(epoch=epoch, execution_id='worker', session_id='sid', generation=0)
    register_worker_execution(db, **scope, kind='compute', adoption_secret='fixture-claim')

    class Store(RuntimeSessionStore):
        def __init__(self, *_args):
            super().__init__(lambda _method, **params: mutate_worker_execution(db, **params), scope,
                             tmp_path / 'outbox')

        def finish(self):
            pass

    seen = {}

    class Agent:
        def __init__(self, **kwargs):
            self.session_prompt_tokens = self.session_completion_tokens = 0

        def run_conversation(self, text, **kwargs):
            seen['history'] = kwargs['conversation_history']
            return {'final_response': 'ok', 'completed': True}

    class Controls:
        def __init__(self, *args):
            self.stopped, self.finish = threading.Event(), threading.Event()
            self.finish.set()

        def approval(self, data):
            pass

        def clarify(self, questions):
            pass

    frame, _ = assignment(tmp_path, monkeypatch)
    monkeypatch.setattr(worker, 'bind_worker_policy', lambda frame: None)
    monkeypatch.setattr(worker, 'discover_profile_mcp', lambda policy: None)
    monkeypatch.setattr(worker, 'retire_agent', lambda agent: None)
    monkeypatch.setattr(worker, 'WorkerControls', Controls)
    monkeypatch.setattr('agent.runtime_session_store.WorkerRPC', lambda home: lambda *a, **k: {'owner_epoch': epoch})
    monkeypatch.setattr('agent.runtime_session_store.RuntimeSessionStore', Store)
    monkeypatch.setattr('tools.process_registry.process_registry.recover_from_checkpoint', lambda: None)
    monkeypatch.setattr('run_agent.AIAgent', Agent)
    monkeypatch.setattr('agent.title_generator.wait_for_title_upgrades', lambda: None)
    try:
        worker.execute(frame, SimpleNamespace(send=lambda kind, **payload: None))

        history = seen['history']
        assert [row['role'] for row in history] == (['user', 'assistant', 'tool'] if recovered else ['user', 'assistant'])
        if recovered:
            result = history[-1]
            assert (result['tool_call_id'], result['effect_disposition']) == ('write', 'unknown')
            assert json.loads(result['content'])['code'] == 'outcome_unknown'
        assert [row['role'] for row in db.get_messages_as_conversation('sid')] == ['user', 'assistant']
    finally:
        db.close()
