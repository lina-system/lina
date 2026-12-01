"""Preview policy is independent of the app, without a new private-content endpoint."""
import pytest
from fastapi.testclient import TestClient


@pytest.fixture
def client(monkeypatch, tmp_path):
    from hermes_cli import web_server as server

    monkeypatch.setattr(server.app.state, "ui_surface", "webapp", raising=False)
    monkeypatch.setattr(server.app.state, "auth_required", False, raising=False)
    (tmp_path / "assets").mkdir()
    monkeypatch.setattr(server.app.state, "web_dist", tmp_path, raising=False)
    return TestClient(server.app)


@pytest.mark.parametrize("surface", ["gateway", "serve", "dashboard"])
def test_preview_assets_are_webapp_only(client, monkeypatch, surface):
    monkeypatch.setattr(client.app.state, "ui_surface", surface)
    for path in ("/assets/webapp-preview.html", "/assets/webapp-guest.html", "/assets/webapp-preview.js"):
        assert client.get(path).status_code == 404
