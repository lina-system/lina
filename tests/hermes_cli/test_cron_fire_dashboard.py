"""Where the Chronos cron-fire webhook reaches the gateway api_server (``web_server_cron``)."""


import pytest

import hermes_cli.config as _cfg_mod
import hermes_cli.web_server_cron as _web_server_cron


@pytest.fixture(autouse=True)
def builtin_provider(monkeypatch):
    from cron.scheduler_provider import InProcessCronScheduler
    monkeypatch.setattr("cron.scheduler_provider.resolve_cron_scheduler", InProcessCronScheduler)


# ── _gateway_fire_endpoint URL resolution ────────────────────────────────


def test_fire_endpoint_default_port(tmp_path, monkeypatch):
    monkeypatch.delenv("API_SERVER_PORT", raising=False)
    monkeypatch.delenv("GATEWAY_MULTIPLEX_PROFILES", raising=False)
    monkeypatch.setattr(_cfg_mod, "load_config", dict)
    url = _web_server_cron._gateway_fire_endpoint("default", tmp_path)
    assert url == "http://127.0.0.1:8642/api/cron/fire"

    # Resolution reads config/.env (and multiplex state) — it must run off the dashboard loop.
    import asyncio
    import threading

    import httpx

    released = threading.Event()
    entered = threading.Event()

    def _blocking_endpoint(_profile, _home):
        entered.set()
        released.wait(3)
        return "http://127.0.0.1:8642/api/cron/fire"

    class _RefusingClient:  # gateway down without a real socket dial: forward returns None
        def __init__(self, *a, **kw):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *exc):
            return False

        async def post(self, url, **kw):
            raise httpx.ConnectError("refused")

    monkeypatch.setattr(_web_server_cron, "_gateway_fire_endpoint", _blocking_endpoint)
    monkeypatch.setattr(_web_server_cron, "_cron_profile_home", lambda p: ("default", tmp_path))
    monkeypatch.setattr(httpx, "AsyncClient", _RefusingClient)

    async def _heartbeat_while_resolving():
        forward = asyncio.ensure_future(
            _web_server_cron._forward_cron_fire_to_gateway("default", "j1", "Bearer x"))
        try:
            assert await asyncio.to_thread(entered.wait, 2)
            assert not forward.done()
        finally:
            released.set()
        return await forward

    assert asyncio.run(_heartbeat_while_resolving()) is None


def test_fire_endpoint_config_yaml_port_wins(tmp_path, monkeypatch):
    """The profile config.yaml port (read via the CANONICAL load_config, per
    the config-read guard) wins over the process env API_SERVER_PORT."""
    monkeypatch.setenv("API_SERVER_PORT", "9999")
    monkeypatch.delenv("GATEWAY_MULTIPLEX_PROFILES", raising=False)
    monkeypatch.setattr(
        _cfg_mod,
        "load_config",
        lambda: {"platforms": {"api_server": {"extra": {"port": 8700}}}},
    )
    url = _web_server_cron._gateway_fire_endpoint("default", tmp_path)
    assert url == "http://127.0.0.1:8700/api/cron/fire"


def test_fire_endpoint_profile_env_port(tmp_path, monkeypatch):
    """A non-default profile reads API_SERVER_PORT from its own .env, not the
    dashboard process env (per-profile-gateway topology)."""
    monkeypatch.setenv("API_SERVER_PORT", "9999")  # dashboard process env
    monkeypatch.delenv("GATEWAY_MULTIPLEX_PROFILES", raising=False)
    monkeypatch.setattr(_cfg_mod, "load_config", dict)
    monkeypatch.setattr(_web_server_cron, "_cron_default_profile", lambda: "default")
    (tmp_path / ".env").write_text("API_SERVER_PORT=8701\n", encoding="utf-8")
    url = _web_server_cron._gateway_fire_endpoint("worker_alpha", tmp_path)
    assert url == "http://127.0.0.1:8701/api/cron/fire"


def test_fire_endpoint_multiplex_profile_prefix(tmp_path, monkeypatch):
    """Multiplex mode: a non-default profile routes through the default
    gateway's port with the /p/<profile>/ prefix mirror."""
    monkeypatch.delenv("API_SERVER_PORT", raising=False)
    monkeypatch.setenv("GATEWAY_MULTIPLEX_PROFILES", "1")
    monkeypatch.setattr(_cfg_mod, "load_config", dict)
    url = _web_server_cron._gateway_fire_endpoint("worker_alpha", tmp_path)
    assert url == "http://127.0.0.1:8642/p/worker_alpha/api/cron/fire"


def test_fire_endpoint_multiplex_reads_port_from_default_listener(tmp_path, monkeypatch):
    """Multiplex mode: only the DEFAULT profile's api_server is bound, so a
    secondary's fire URL must use the default home's port — not the
    secondary's own config.yaml/.env port, which nothing listens on
    (PR #84755). Real config files, real load_config()."""
    default_home = tmp_path / "root"
    worker_home = default_home / "profiles" / "worker_alpha"
    default_home.mkdir()
    worker_home.mkdir(parents=True)
    (default_home / "config.yaml").write_text(
        "gateway:\n  multiplex_profiles: true\n"
        "platforms:\n  api_server:\n    extra:\n      port: 8650\n",
        encoding="utf-8",
    )
    (worker_home / "config.yaml").write_text(
        "platforms:\n  api_server:\n    enabled: false\n    extra:\n      port: 8702\n",
        encoding="utf-8",
    )
    (worker_home / ".env").write_text("API_SERVER_PORT=8701\n", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(default_home))
    monkeypatch.delenv("API_SERVER_PORT", raising=False)
    monkeypatch.delenv("GATEWAY_MULTIPLEX_PROFILES", raising=False)
    monkeypatch.setattr(_web_server_cron, "_cron_default_profile", lambda: "default")

    url = _web_server_cron._gateway_fire_endpoint("worker_alpha", worker_home)

    assert url == "http://127.0.0.1:8650/p/worker_alpha/api/cron/fire"
    # Forcing the retired opt-out off no longer restores per-profile routing: multiplex-only
    # means the secondary has no listener of its own, so a fire URL aimed at its port would
    # reach nothing. The /p/<profile>/ mirror on the default listener is the only live target.
    monkeypatch.setenv("GATEWAY_MULTIPLEX_PROFILES", "0")
    assert _web_server_cron._gateway_fire_endpoint("worker_alpha", worker_home) == (
        "http://127.0.0.1:8650/p/worker_alpha/api/cron/fire"
    )


# ── _gateway_intentionally_stopped (durable operator intent) ──────────────


def _stopped_check_home(monkeypatch, tmp_path):
    """Point the profile resolver at tmp_path so the check reads our file."""
    monkeypatch.setattr(
        _web_server_cron, "_cron_profile_home", lambda p: ("default", tmp_path)
    )


def test_intentionally_stopped_true_on_desired_state_stopped(tmp_path, monkeypatch):
    _stopped_check_home(monkeypatch, tmp_path)
    (tmp_path / "gateway_state.json").write_text(
        '{"gateway_state":"stopped","desired_state":"stopped"}', encoding="utf-8"
    )
    assert _web_server_cron._gateway_intentionally_stopped("default") is True


def test_intentionally_stopped_false_when_desired_running(tmp_path, monkeypatch):
    """Crash loop / transient outage: runtime says stopped but operator intent
    is running -> stay on the retryable path."""
    _stopped_check_home(monkeypatch, tmp_path)
    (tmp_path / "gateway_state.json").write_text(
        '{"gateway_state":"startup_failed","desired_state":"running"}',
        encoding="utf-8",
    )
    assert _web_server_cron._gateway_intentionally_stopped("default") is False


def test_intentionally_stopped_false_on_legacy_file_without_desired_state(
    tmp_path, monkeypatch
):
    """Legacy gateway_state.json (no desired_state) must NOT count as
    intentional — the volatile runtime field can read 'stopped' during
    transient windows. Fail open to the retryable path."""
    _stopped_check_home(monkeypatch, tmp_path)
    (tmp_path / "gateway_state.json").write_text(
        '{"gateway_state":"stopped"}', encoding="utf-8"
    )
    assert _web_server_cron._gateway_intentionally_stopped("default") is False


def test_intentionally_stopped_false_on_missing_or_bad_file(tmp_path, monkeypatch):
    _stopped_check_home(monkeypatch, tmp_path)
    assert _web_server_cron._gateway_intentionally_stopped("default") is False
    (tmp_path / "gateway_state.json").write_text("{not json", encoding="utf-8")
    assert _web_server_cron._gateway_intentionally_stopped("default") is False
    (tmp_path / "gateway_state.json").write_text('["list"]', encoding="utf-8")
    assert _web_server_cron._gateway_intentionally_stopped("default") is False


def test_intentionally_stopped_false_when_profile_resolution_fails(monkeypatch):
    """Exception-safe: any resolution failure (unknown profile, bad name)
    returns False — never blocks the retryable path."""
    def boom(profile):
        raise RuntimeError("no such profile")

    monkeypatch.setattr(_web_server_cron, "_cron_profile_home", boom)
    assert _web_server_cron._gateway_intentionally_stopped("ghost") is False
