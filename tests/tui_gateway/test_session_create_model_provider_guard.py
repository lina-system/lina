"""``session.create`` stores the composer's model override as the session's own pick.

LINA keeps no model catalog, so it cannot judge a model×provider pair before the first turn: the
pair is stored as given, for magpie and for a custom endpoint alike.
"""

import logging

import pytest


@pytest.fixture
def _create(monkeypatch, tmp_path):
    monkeypatch.setattr("hermes_cli.banner.prefetch_update_check", lambda: None)
    from tui_gateway import server

    (tmp_path / "config.yaml").write_text("model:\n  default: claude-sonnet-4\n  provider: magpie\n", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.setattr(server, "_sessions", {})
    monkeypatch.setattr(server, "_load_cfg", dict)
    monkeypatch.setattr(server, "_profile_home", lambda *a: None)
    monkeypatch.setattr(server, "_enable_gateway_prompts", lambda: None)
    monkeypatch.setattr(server, "_schedule_agent_build", lambda *a: None)
    monkeypatch.setattr(server, "_schedule_session_cap_enforcement", lambda: None)
    monkeypatch.setattr(server, "_register_session_cwd", lambda *a: None)
    monkeypatch.setattr(server, "_project_info_for_cwd", lambda *a: None)
    return lambda params: (server._methods["session.create"]("r1", {"cols": 80, **params}), server._sessions)


@pytest.mark.parametrize("params", [
    {"model": "gpt-5.5", "provider": "magpie"},
    {"model": "gpt-5.5", "provider": "custom:local"},  # custom endpoint: Hermes cannot know its models
])
def test_session_create_keeps_the_composer_pair(_create, params):
    response, sessions = _create(params)

    assert "error" not in response, response
    session = sessions[response["result"]["session_id"]]
    assert session["model_override"] == {"model": params["model"], "provider": params["provider"]}


def test_session_create_logs_when_a_client_override_beats_the_profile_default(_create, caplog, monkeypatch):
    """A composer pick silently decided every new chat's model; agent.log must name it (#107410)."""
    from tui_gateway import server

    monkeypatch.setattr(server, "_session_default_route", lambda session: ("deepseek-v4-flash", ""))
    with caplog.at_level(logging.INFO):
        response, _ = _create({"model": "gpt-5.5", "provider": "magpie"})
        pinned = [r.getMessage() for r in caplog.records if "client override" in r.getMessage()]
        caplog.clear()
        _create({})
        unpinned = [r.getMessage() for r in caplog.records if "client override" in r.getMessage()]

    assert len(pinned) == 1
    assert response["result"]["stored_session_id"] in pinned[0]
    assert "gpt-5.5" in pinned[0] and "magpie" in pinned[0] and "deepseek-v4-flash" in pinned[0]
    assert unpinned == []
