"""A keyed ``providers.<key>`` entry exposes its durable key and ``key_env``."""

from __future__ import annotations

import hermes_yaml as yaml


ENDPOINT = "https://api.b.ai/v1"


def _write_keyed_provider_home(tmp_path, monkeypatch, *, extra_config=None):
    hermes_home = tmp_path / ".hermes"
    hermes_home.mkdir()
    monkeypatch.setenv("HERMES_HOME", str(hermes_home))
    config = {
        "model": {"default": "b-ai-model", "provider": "b-ai"},
        "providers": {
            "b-ai": {
                "name": "B.AI",
                "base_url": ENDPOINT,
            }
        },
    }
    if extra_config:
        config["providers"]["b-ai"].update(extra_config)
    (hermes_home / "config.yaml").write_text(yaml.safe_dump(config), encoding="utf-8")
    return hermes_home


def test_get_named_custom_provider_exposes_provider_key_and_key_env(
    tmp_path, monkeypatch
):
    _write_keyed_provider_home(
        tmp_path, monkeypatch, extra_config={"key_env": "B_AI_API_KEY"}
    )
    monkeypatch.setenv("B_AI_API_KEY", "sk-from-env")

    from hermes_cli.runtime_provider import _get_named_custom_provider

    entry = _get_named_custom_provider("b-ai")
    assert entry is not None
    assert entry.get("provider_key") == "b-ai"
    assert entry.get("key_env") == "B_AI_API_KEY"
    assert entry.get("name") == "B.AI"
    assert entry.get("base_url") == ENDPOINT
