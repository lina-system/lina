"""A provider plugin's ``api_mode`` outside the closed set degrades to ``chat_completions``.

The test drives a REAL plugin discovered from an isolated HERMES_HOME through every gate between
the profile and the agent (``providers.determine_api_mode`` → ``runtime_provider`` →
``agent_init._resolve_api_mode``).
"""

from __future__ import annotations

import sys
from types import SimpleNamespace

import pytest

_PLUGIN_SOURCE = '''\
from providers import register_provider
from providers.base import ProviderProfile


register_provider(ProviderProfile(name="__NAME__", auth_type="api_key", env_vars=("__ENV__",),
    base_url="https://relay.example.test/v1", api_mode="__MODE__", fallback_models=("example-model",)))
'''


@pytest.fixture
def install_dialect_plugin(tmp_path, monkeypatch):
    """Write a model-provider plugin under a temp HERMES_HOME."""
    installed: list[str] = []

    def _install(name: str, mode: str) -> None:
        env = f"{name.upper().replace('-', '_')}_API_KEY"
        plugin_dir = tmp_path / "hermes" / "plugins" / "model-providers" / name
        plugin_dir.mkdir(parents=True, exist_ok=True)
        (plugin_dir / "plugin.yaml").write_text(
            f"name: {name}\nkind: model-provider\nversion: 0.0.1\ndescription: dialect fixture\n", encoding="utf-8")
        source = _PLUGIN_SOURCE.replace("__ENV__", env).replace("__NAME__", name).replace("__MODE__", mode)
        (plugin_dir / "__init__.py").write_text(source, encoding="utf-8")
        monkeypatch.setenv("HERMES_HOME", str(tmp_path / "hermes"))
        monkeypatch.setenv(env, "sk-fixture")
        import providers as _pkg
        _pkg._discovered = False
        for mod in [m for m in sys.modules if m.startswith("_hermes_user_provider")]:
            del sys.modules[mod]
        installed.append(name)

    yield _install

    import providers as _pkg
    for name in installed:
        _pkg._REGISTRY.pop(name, None)
        for alias, canonical in list(_pkg._ALIASES.items()):
            if canonical == name:
                _pkg._ALIASES.pop(alias, None)
    _pkg._PROVIDER_LIST_CACHE = None


def _agent_ladder_mode(provider: str, base_url: str, api_mode: str) -> str:
    from agent.agent_init import _resolve_api_mode
    agent = SimpleNamespace(provider=provider, model="example-model", _base_url_hostname="relay.example.test",
                            _base_url_lower=base_url.lower(), api_mode=None)
    _resolve_api_mode(agent, api_mode, base_url)
    return agent.api_mode


def test_unregistered_profile_mode_still_degrades_to_chat_completions(install_dialect_plugin):
    """The sets stay closed: a profile naming an api_mode outside them is not admitted."""
    from hermes_cli.providers import determine_api_mode
    from hermes_cli.runtime_provider import _parse_api_mode, resolve_runtime_provider

    install_dialect_plugin("example-bogus", "bogus_mode")

    assert determine_api_mode("example-bogus", "https://relay.example.test/v1") == "chat_completions"
    assert resolve_runtime_provider(requested="example-bogus", target_model="example-model")["api_mode"] == "chat_completions"
    assert _parse_api_mode("bogus_mode") is None
    assert _agent_ladder_mode("example-bogus", "https://relay.example.test/v1", "bogus_mode") == "chat_completions"
