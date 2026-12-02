"""Behavior parity at lifecycle helpers extracted before the main merge."""
from types import SimpleNamespace



def test_canonical_readiness_blames_the_pin_not_the_chain_tail(monkeypatch):
    """#124939 on the authority path: a chain that resolves only at its tail must not send
    onboarding after a provider the user never pinned."""
    from hermes_cli.runtime_readiness import check_runtime_readiness
    monkeypatch.setattr('hermes_cli.main._has_any_provider_configured', lambda **kw: True)
    monkeypatch.setattr('hermes_cli.config.load_config',
                        lambda: {'model': {'provider': 'zai', 'default': 'glm-5.3'}})
    monkeypatch.setattr('hermes_cli.runtime_provider.resolve_runtime_provider', lambda **kw: {
        'provider': 'openrouter', 'api_key': '', 'source': 'pool'})
    result = check_runtime_readiness()
    assert result == {'ok': False, 'provider': 'zai', 'model': 'glm-5.3', 'source': 'pool',
                      'error': 'No usable credentials found for zai.'}


def test_local_launch_bootstraps_before_provider_guard(monkeypatch):
    from hermes_cli.gateway_chat_startup import ensure_launch_provider
    events = []
    monkeypatch.delenv('HERMES_TUI_GATEWAY_URL', raising=False)
    monkeypatch.setattr('hermes_cli.free_tier_bootstrap.run_bootstrap',
                        lambda **kw: events.append(('boot', kw)))
    monkeypatch.setattr('hermes_cli.main._has_any_provider_configured',
                        lambda: events.append('inventory') or True)
    assert ensure_launch_provider(SimpleNamespace())
    assert events == [('boot', {'announce': False}), 'inventory']
