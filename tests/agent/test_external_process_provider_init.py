"""External-process profiles receive their resolved ACP launch details at client construction."""

from types import SimpleNamespace


def test_explicit_client_kwargs_injects_command_for_any_external_process_profile(monkeypatch):
    from agent.agent_init import _explicit_client_kwargs
    from providers.base import ProviderProfile

    profile = ProviderProfile(name="test-process-provider", auth_type="external_process")
    monkeypatch.setattr("providers.get_provider_profile", lambda _name: profile)
    agent = SimpleNamespace(
        provider="test-process-provider", acp_command="/tmp/test-process", acp_args=["--acp", "--stdio"])

    kwargs = _explicit_client_kwargs(agent, "process-placeholder", "acp://test-process", None)

    assert kwargs["command"] == "/tmp/test-process"
    assert kwargs["args"] == ["--acp", "--stdio"]


def test_should_stream_is_off_for_any_external_process_profile(monkeypatch):
    """Streaming is disabled for every ACP provider, keyed on the profile — not on the ``acp://``
    marker alone and not on one vendor's slug."""
    from agent.turn_api_call import _should_stream
    from providers.base import ProviderProfile

    profile = ProviderProfile(name="acme-acp", auth_type="external_process")
    monkeypatch.setattr("providers.get_provider_profile", lambda name: profile if name == "acme-acp" else None)
    make = lambda provider: SimpleNamespace(
        provider=provider, base_url="https://proxy.example.invalid/v1", _has_stream_consumers=lambda: True)

    assert _should_stream(make("acme-acp")) is False
    assert _should_stream(make("acme-http")) is True
