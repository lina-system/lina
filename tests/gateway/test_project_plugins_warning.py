"""A session's start notice (``config_warning``) reaches the client: through ``session.create``'s strict
wire contract, and printed by the classic CLI."""
from types import SimpleNamespace

import pytest


async def _owner(home, monkeypatch):
    from gateway import run
    from gateway.config import GatewayConfig
    from gateway.session import SessionStore
    from gateway.session_authority import initialize_session_authority
    from gateway.session_controls import AuthorityConnection
    monkeypatch.setattr(run, '_hermes_home', home)
    monkeypatch.setenv('HERMES_HOME', str(home))
    store = SessionStore(home / 'sessions', GatewayConfig())
    runner = SimpleNamespace(session_store=store, _session_db=store._db, adapters={}, _draining=False,
                             _cached_agent_for=lambda route: None, _adapter_for_source=lambda source: None,
                             _evict_cached_agent=lambda route: None)
    owner = await initialize_session_authority(runner, profile_id=str(home), instance_id='fixture')
    # This fixture's runner has no adapter table: hand session.info the session's frozen policy.
    from gateway import session_policy
    from hermes_state_local import local_receipt
    monkeypatch.setattr(session_policy, 'policy_for_source', lambda runner, source: session_policy.restore_policy(
        local_receipt(owner.db, source.chat_id)['policy']))
    return owner, AuthorityConnection(owner, object(), {'user_id': 'owner'})


@pytest.mark.asyncio
async def test_session_create_carries_the_notice_through_its_strict_wire_contract(tmp_path, monkeypatch):
    """The notice also rides the snapshot ``session.create`` returns: it must pass that method's declared
    result contract (strict here, as under ``HERMES_TEST_ISOLATION``)."""
    from tui_gateway.contracts import registry
    monkeypatch.setattr(registry, 'STRICT', True)
    home, repo = tmp_path / 'home', tmp_path / 'repo'
    home.mkdir()
    (home / 'config.yaml').write_text(
        'platform_toolsets: {cli: []}\nmodel: {provider: custom, default: m, base_url: http://x.invalid/v1}\n')
    repo.mkdir()
    owner, connection = await _owner(home, monkeypatch)

    async def create(request_id, local):
        connection.native_owner = local  # the gateway's own ticketed attach, or a remote client
        reply = await connection.dispatch({'id': 1, 'method': 'session.create', 'params': {
            'request_id': request_id, 'source': 'cli', 'cwd': str(repo), 'toolsets': [],
            'client_env': {'HERMES_EPHEMERAL_SYSTEM_PROMPT': 'P'}}})
        assert 'result' in reply, reply
        return reply['result']['info'].get('config_warning') or ''
    try:
        assert 'not attached to this gateway locally' in await create('remote', False)
    finally:
        await connection.close()
        owner.db.close()


def test_classic_cli_prints_the_sessions_config_warning(capsys):
    from hermes_cli.gateway_session_store import GatewaySessionStore

    class Connection:
        final = False

        def call(self, method, **params):
            if method == 'runtime.describe':
                return {'session_create': {'parameters': []}}
            return {'stored_session_id': 'sid', 'info': {'config_warning': 'project plugins in /r are not loaded'}}

        def state(self, sid):
            return SimpleNamespace(adopt_snapshot=lambda snapshot: None)
    GatewaySessionStore(Connection()).create({})
    assert 'Warning: project plugins in /r are not loaded' in capsys.readouterr().err
