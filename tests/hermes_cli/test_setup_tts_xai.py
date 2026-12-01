"""xAI TTS setup step: credential selection."""

import pytest


def test_tts_xai_step_uses_existing_api_key(monkeypatch):
    """An existing XAI_API_KEY is used without prompting for another credential."""
    from hermes_cli import setup_tts

    messages = []
    monkeypatch.setattr(setup_tts._setup, "get_env_value", lambda key: "xai-key" if key == "XAI_API_KEY" else "")
    monkeypatch.setattr(setup_tts._setup, "print_success", lambda msg: messages.append(msg))
    monkeypatch.setattr(setup_tts._setup, "prompt", lambda *a, **k: "")
    monkeypatch.setattr(setup_tts._setup, "prompt_choice", lambda *a, **k: pytest.fail("no prompt expected"))

    config = {}
    assert setup_tts._tts_xai_step(config) == "xai"
    assert len(messages) == 1 and "XAI_API_KEY" in messages[0]
