"""Worker history recovers an unanswered parent tool call on request."""
import json
from contextlib import closing
from pathlib import Path

from agent.runtime_session_store import RuntimeSessionStore
from hermes_state import SessionDB
from hermes_state_runtime import begin_runtime_epoch, mutate_worker_execution, register_worker_execution


def test_worker_history_recovers_unanswered_tool_call_only_when_requested(tmp_path: Path) -> None:
    sid = 'interrupted'
    with SessionDB(tmp_path / 'state.db') as db:
        db.create_session(sid, 'cli')
        db.append_message(sid, 'user', 'Read the sample.')
        db.append_message(sid, 'assistant', '', finish_reason='tool_calls', tool_calls=[
            {'id': 'read', 'type': 'function', 'function': {'name': 'read_file', 'arguments': '{}'}},
        ])
        epoch = begin_runtime_epoch(db, instance_id='fixture')
        scope = dict(epoch=epoch, execution_id='worker', session_id=sid, generation=0)
        register_worker_execution(db, **scope, kind='compute', adoption_secret='fixture-claim')
        with closing(RuntimeSessionStore(
            lambda _method, **params: mutate_worker_execution(db, **params), scope, tmp_path / 'outbox',
        )) as store:
            default = store.get_messages_as_conversation(sid, repair_alternation=True, include_row_ids=True)
            recovered = store.get_messages_as_conversation(
                sid, repair_alternation=True, include_row_ids=True, recover_parent_tool_round=True,
            )
            explicit_false = store.get_messages_as_conversation(
                sid, repair_alternation=True, include_row_ids=True, recover_parent_tool_round=False,
            )

        assert default == explicit_false == db.get_messages_as_conversation(
            sid, repair_alternation=True, include_row_ids=True,
        )
        assert [row['role'] for row in default] == ['user']
        assert [row['role'] for row in recovered] == ['user', 'assistant', 'tool']
        assert recovered[1]['tool_calls'][0]['id'] == 'read'
        result = recovered[-1]
        assert (result['role'], result['tool_call_id'], result['effect_disposition']) == ('tool', 'read', 'unknown')
        assert json.loads(result['content'])['code'] == 'outcome_unknown'
