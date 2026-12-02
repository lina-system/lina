"""A confirmed Browser model lock on a canonical API turn is never served by another runtime (main parity)."""


def test_locked_turn_served_by_another_runtime_settles_failed(api):
    """Main's settlement refusal: a locked turn whose agent ran on another provider/model is a
    failed turn carrying the mismatch, never a completed answer from the wrong runtime."""
    from types import SimpleNamespace
    from gateway.run_turn_runner import _settle_api_runtime_lock
    from gateway.session_api_turn import api_execution

    agent = SimpleNamespace(provider='custom', model='backup-model', _hermes_api_runtime={'provider': 'custom'})
    result, captured = {'final_response': 'BACKUP_OK', 'completed': True}, {'usage': {}}
    token = api_execution.set({'adapter': api, 'settings': {
        'confirmed_runtime_lock': True, 'route': {'provider': 'custom', 'model': 'primary-model'},
        'route_source': 'raw_request'}})
    try:
        _settle_api_runtime_lock(agent, result, captured)
    finally:
        api_execution.reset(token)
    assert result['failed'] is True and result['completed'] is False and result['final_response'] == ''
    assert 'confirmed model lock runtime mismatch' in result['error']
