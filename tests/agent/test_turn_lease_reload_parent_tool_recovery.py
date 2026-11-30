"""A turn that waited for the session lease reloads a bridge session's unanswered call as outcome unknown."""
import json

import pytest

from tests.agent.test_turn_facade_lease import _admit, _agent


@pytest.mark.parametrize('pin, recovered', [({'tools': ['read_file', 'write_file']}, True), (None, False)])
def test_waited_reload_recovers_only_bridge_rounds(tmp_path, monkeypatch, pin, recovered):
    from hermes_state import SessionDB

    monkeypatch.setattr('agent.turn_liveness.resolve_turn_liveness_settings', lambda cfg: (None, 1.0))
    db = SessionDB(tmp_path / 'state.db')
    db.create_session('s1', 'cli')
    if pin is not None:
        db.update_session_tool_names('s1', pin)
    db.append_message('s1', 'user', 'Write the sample.')
    db.append_message('s1', 'assistant', '', finish_reason='tool_calls', tool_calls=[
        {'id': 'write', 'type': 'function', 'function': {'name': 'write_file', 'arguments': '{}'}},
    ])
    acquire = db.acquire_session_turn_lease

    def acquire_after_wait(session_id, holder, **kwargs):
        kwargs['on_wait'](0.0)
        return acquire(session_id, holder, **kwargs)

    monkeypatch.setattr(db, 'acquire_session_turn_lease', acquire_after_wait)
    admission = _admit(_agent(db), [{'role': 'user', 'content': 'stale'}])
    try:
        history = admission.conversation_history
        if recovered:
            assert [row['role'] for row in history] == ['user', 'assistant', 'tool']
            assert (history[-1]['tool_call_id'], history[-1]['effect_disposition']) == ('write', 'unknown')
            assert json.loads(history[-1]['content'])['code'] == 'outcome_unknown'
        else:
            assert [row['role'] for row in history] == ['user']
        assert [row['role'] for row in db.get_messages_as_conversation('s1')] == ['user', 'assistant']
    finally:
        admission.lease.release()
        db.close()
