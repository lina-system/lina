"""A desktop check must not reinterpret unreadable channel config as main."""
from pathlib import Path

import pytest

from hermes_cli.source_check import check_for_updates


@pytest.mark.parametrize("content", ["update: [", "- not-a-mapping", b"\xff"])
def test_invalid_config_refuses_desktop_channel_probe(tmp_path, monkeypatch, content):
    home = tmp_path / "home"
    home.mkdir()
    config = home / "config.yaml"
    config.write_bytes(content.encode() if isinstance(content, str) else content)
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.setenv("HERMES_IGNORE_USER_CONFIG", "0")
    root = Path(__file__).resolve().parents[2]
    with pytest.raises(RuntimeError, match="config"):
        check_for_updates(install_root=root, home=home)
    assert config.read_bytes() == (content.encode() if isinstance(content, str) else content)
