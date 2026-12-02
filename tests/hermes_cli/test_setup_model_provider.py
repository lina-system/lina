"""Regression tests for the setup summary."""

from __future__ import annotations

from hermes_cli.config import load_config, save_config
from hermes_cli.setup import _print_setup_summary


def _clear_provider_env(monkeypatch):
    for key in (
        "HERMES_INFERENCE_PROVIDER",
        "OPENAI_BASE_URL",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GLM_API_KEY",
        "KIMI_API_KEY",
        "MINIMAX_API_KEY",
        "MINIMAX_CN_API_KEY",
        "ANTHROPIC_TOKEN",
        "ANTHROPIC_API_KEY",
    ):
        monkeypatch.delenv(key, raising=False)


def test_setup_summary_local_browser_unavailable_without_chromium(
    tmp_path, monkeypatch, capsys
):
    """End-to-end: browser-harness present but no Chromium in local mode must
    render as unavailable with an install hint — not a false 'available'.

    Unlike the mocked-feature tests above, this drives the real
    ``get_nous_subscription_features`` so the surface stays aligned with the
    launcher's Chromium selection (``hermes_cli.browser_runtime.chromium_executable``).
    """
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    _clear_provider_env(monkeypatch)

    cfg = load_config()
    browser_cfg = cfg.get("browser")
    if not isinstance(browser_cfg, dict):
        browser_cfg = {}
        cfg["browser"] = browser_cfg
    browser_cfg["cloud_provider"] = "local"
    save_config(cfg)

    # Only stub the readiness probes; the feature resolver itself is real.
    monkeypatch.setattr("hermes_cli.nous_subscription._has_browser_harness", lambda: True)
    monkeypatch.setattr(
        "hermes_cli.nous_subscription.get_nous_portal_account_info",
        lambda *a, **k: None,
    )
    monkeypatch.setattr("hermes_cli.browser_runtime.chromium_executable", lambda **_kw: None)
    monkeypatch.setattr(
        "agent.auxiliary_client.get_available_vision_backends", list
    )

    _print_setup_summary(load_config(), tmp_path)
    output = capsys.readouterr().out

    assert "Browser Automation (Local browser)" not in output
    assert "hermes pm install chromium" in output
