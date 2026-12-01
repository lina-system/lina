"""A plugin enabled after the web server imported must serve its backend API on the first
request — no restart — and stop serving once disabled."""

import json

import pytest

from hermes_cli import web_server


@pytest.fixture
def client(_isolate_hermes_home):
    from starlette.testclient import TestClient

    from hermes_cli.web_server import _SESSION_HEADER_NAME, _SESSION_TOKEN, app

    original_routes = list(app.router.routes)
    web_server._dashboard_plugins_cache = None
    c = TestClient(app)
    c.headers[_SESSION_HEADER_NAME] = _SESSION_TOKEN
    try:
        yield c
    finally:
        app.router.routes[:] = original_routes
        web_server._dashboard_plugins_cache = None


def _add_late_plugin(bundled) -> None:
    dash = bundled / "late-probe" / "dashboard"
    dash.mkdir(parents=True)
    (dash / "manifest.json").write_text(json.dumps({"name": "late-probe", "api": "plugin_api.py"}))
    (dash / "plugin_api.py").write_text(
        "from fastapi import APIRouter\nrouter = APIRouter()\n"
        "@router.get('/ping')\nasync def ping():\n    return {'pong': True}\n"
    )


def _set_disabled(names: list) -> None:
    from hermes_cli.config import load_config, save_config
    cfg = load_config()
    cfg.setdefault("plugins", {})["disabled"] = names
    save_config(cfg)


def test_plugin_enabled_after_startup_serves_without_restart(client, tmp_path, monkeypatch):
    bundled = tmp_path / "bundled-plugins"
    monkeypatch.setenv("HERMES_BUNDLED_PLUGINS", str(bundled))
    _add_late_plugin(bundled)
    _set_disabled(["late-probe"])

    assert client.get("/api/plugins/late-probe/ping").status_code == 404
    _set_disabled([])

    first = client.get("/api/plugins/late-probe/ping", follow_redirects=False)
    assert (first.status_code, first.json()) == (200, {"pong": True})
    assert client.get("/api/plugins/late-probe/missing").status_code == 404

    _set_disabled(["late-probe"])
    assert client.get("/api/plugins/late-probe/ping").status_code == 404

