"""A MoA preset dropped from the payload must leave config.yaml.

``PUT /api/model/moa`` expresses a deletion by OMITTING the preset from
``presets``. The save used ``save_config(..., merge_existing=True)``, whose
``_deep_merge`` recurses dict-over-dict and therefore restored every omitted
preset from disk — the GUI's delete button returned ok while the preset stayed
in config.yaml forever. ``presets`` is authoritative on write; undeclared
sibling keys (``save_traces``, ``trace_dir``) must still survive (#58819), and
other config sections must not be clobbered (#89184).

Real config pipeline against a temp HERMES_HOME — a mocked save cannot show the
merge that caused the bug.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys


def _seed(home, monkeypatch, moa: dict, **sections) -> None:
    from ruamel.yaml import YAML

    monkeypatch.setenv("HERMES_HOME", str(home))
    with (home / "config.yaml").open("w", encoding="utf-8") as fh:
        YAML(typ="rt").dump({"moa": moa, **sections}, fh)


def _three_presets() -> dict:
    return {
        "default_preset": "keep_a",
        "presets": {
            "keep_a": {
                "reference_models": [{"provider": "openai-codex", "model": "gpt-5.5"}],
                "aggregator": {"provider": "anthropic", "model": "claude-opus-5"},
                "enabled": True,
            },
            "doomed": {
                "reference_models": [{"provider": "openai-codex", "model": "gpt-5.6-luna"}],
                "aggregator": {"provider": "anthropic", "model": "claude-opus-5"},
                "enabled": True,
            },
            "keep_b": {
                "reference_models": [{"provider": "openai-codex", "model": "gpt-5.7"}],
                "aggregator": {"provider": "anthropic", "model": "claude-opus-5"},
                "enabled": True,
            },
        },
    }


def test_named_map_does_not_receive_schema_default_on_load(tmp_path, monkeypatch):
    """An explicit named map owns its names; loader defaults must not add ``default``."""
    home = tmp_path / ".hermes"
    home.mkdir()
    _seed(home, monkeypatch, _three_presets())

    from hermes_cli.config import load_config

    loaded = load_config()
    assert set(loaded["moa"]["presets"]) == {"keep_a", "doomed", "keep_b"}


def test_named_map_stays_authoritative_in_a_fresh_process_and_backup_fallback(tmp_path, monkeypatch):
    """A restart and last-known-good fallback must not reinsert the schema ``default``."""
    home = tmp_path / ".hermes"
    home.mkdir()
    _seed(home, monkeypatch, _three_presets())

    from hermes_cli.config import load_config

    # The first valid load creates the real ``good`` backup used by a fresh process.
    assert set(load_config()["moa"]["presets"]) == {"keep_a", "doomed", "keep_b"}
    (home / "config.yaml").write_text("moa: [unterminated\n", encoding="utf-8")

    probe = (
        "import json; from hermes_cli.config import load_config; "
        "print(json.dumps(sorted(load_config()['moa']['presets'])))"
    )
    result = subprocess.run(
        [sys.executable, "-B", "-c", probe],
        cwd=__import__("pathlib").Path(__file__).resolve().parents[2],
        env={**os.environ, "HERMES_HOME": str(home)},
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    assert json.loads(result.stdout.splitlines()[-1]) == ["doomed", "keep_a", "keep_b"]


def test_missing_moa_map_still_receives_schema_defaults(tmp_path, monkeypatch):
    """Without a user MoA map, the built-in default remains available."""
    home = tmp_path / ".hermes"
    home.mkdir()
    monkeypatch.setenv("HERMES_HOME", str(home))
    (home / "config.yaml").write_text("model: {}\n", encoding="utf-8")

    from hermes_cli.config import DEFAULT_CONFIG, load_config
    from hermes_cli.moa_config import normalize_moa_config

    actual = normalize_moa_config(load_config()["moa"])
    expected = normalize_moa_config(DEFAULT_CONFIG["moa"])
    assert actual == expected
