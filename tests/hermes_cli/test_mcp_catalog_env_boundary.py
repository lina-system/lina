"""Security boundary tests for dashboard MCP catalog credential writes."""

from __future__ import annotations

import os
from pathlib import Path

import pytest
import hermes_yaml as yaml
from fastapi.testclient import TestClient

from hermes_cli.web_server import app


@pytest.fixture
def catalog_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, _isolate_hermes_home):
    """Install one synthetic API-key catalog entry in the isolated test home."""
    from hermes_constants import get_hermes_home
    from hermes_cli.config import invalidate_env_cache

    catalog = tmp_path / "optional-mcps"
    entry_dir = catalog / "demo"
    entry_dir.mkdir(parents=True)
    (entry_dir / "manifest.yaml").write_text(
        yaml.safe_dump(
            {
                "manifest_version": 1,
                "name": "demo",
                "description": "Synthetic dashboard boundary fixture",
                "source": "https://example.test/demo",
                "transport": {
                    "type": "stdio",
                    "command": "demo-mcp",
                },
                "auth": {
                    "type": "api_key",
                    "env": [
                        {
                            "name": "DEMO_API_KEY",
                            "prompt": "Demo API key",
                            "secret": True,
                        }
                    ],
                },
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("HERMES_OPTIONAL_MCPS", str(catalog))
    invalidate_env_cache()
    return get_hermes_home()


@pytest.fixture
def client():
    with TestClient(app) as test_client:
        yield test_client


def test_catalog_accepts_declared_credential(
    client: TestClient,
    catalog_env: Path,
    monkeypatch: pytest.MonkeyPatch,
):
    from hermes_cli import mcp_config
    from agent.secret_scope import get_secret
    from tools.connectors.mcp import _CatalogBackend

    probes: list[str] = []

    def probe(name, cfg, **_kwargs):
        # The credential is in scope for the probe, and nothing is saved before it answers.
        assert get_secret("DEMO_API_KEY") == "valid-demo-value"
        assert not (catalog_env / ".env").exists()
        assert "demo" not in mcp_config._get_mcp_servers()
        probes.append(name)
        return [("demo_tool", "")]

    monkeypatch.setattr(mcp_config, "_probe_single_server", probe)

    assert _CatalogBackend().install(
        "demo", {"DEMO_API_KEY": "valid-demo-value"}
    ) == ["demo_tool"]
    assert probes == ["demo"]
    assert "demo" in mcp_config._get_mcp_servers()
    assert "DEMO_API_KEY=valid-demo-value" in (
        catalog_env / ".env"
    ).read_text(encoding="utf-8")


def test_process_supplied_catalog_root_remains_supported(catalog_env: Path):
    from hermes_cli.mcp_catalog import get_entry

    assert get_entry("demo") is not None


def test_connection_card_install_keeps_env_file_secrets_only(
    client: TestClient,
    catalog_env: Path,
    monkeypatch: pytest.MonkeyPatch,
):
    """The connector-card backend (Desktop/TUI/CLI setup card) makes the same secrets-only split
    as the terminal install: a declared non-secret lands in the server block, never in .env."""
    from hermes_cli import mcp_config
    from tools.connectors.mcp import _CatalogBackend

    catalog_root = Path(os.environ["HERMES_OPTIONAL_MCPS"])
    manifest_path = catalog_root / "demo" / "manifest.yaml"
    manifest = yaml.safe_load(manifest_path.read_text(encoding="utf-8"))
    manifest["transport"]["env"] = {"DEMO_BASE_URL": "${DEMO_BASE_URL}"}
    manifest["auth"]["env"] = [
        {"name": "DEMO_API_KEY", "prompt": "Demo API key", "secret": True},
        {"name": "DEMO_BASE_URL", "prompt": "Demo base URL", "secret": False},
    ]
    manifest_path.write_text(yaml.safe_dump(manifest), encoding="utf-8")
    monkeypatch.setattr(mcp_config, "_probe_single_server", lambda name, cfg, **_k: [("demo_tool", "")])

    _CatalogBackend().install(
        "demo", {"DEMO_API_KEY": "valid-demo-value", "DEMO_BASE_URL": "https://demo.example.test"}
    )

    env_text = (catalog_env / ".env").read_text(encoding="utf-8")
    assert "DEMO_API_KEY=valid-demo-value" in env_text
    assert "DEMO_BASE_URL" not in env_text and "https://demo.example.test" not in env_text
    assert mcp_config._get_mcp_servers()["demo"]["env"]["DEMO_BASE_URL"] == "https://demo.example.test"
