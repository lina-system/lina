"""LINA Helper tools reach a real session through builtin discovery, not a hand import.

Each case runs a fresh interpreter: the pytest process has already imported ``tools.lina_helper.tool``
(``test_lina_helper_tools.py``), which would hide a module that discovery never loads.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

import hermes_yaml as yaml

ROOT = Path(__file__).resolve().parents[2]
BASIC = ["mac_use", "mac_status", "mac_screenshot"]
UNLOCK = ["mac_unlock_status", "mac_unlock", "mac_unlock_revoke"]
REMOTE = {"macs": {"box": {"host": "box-1"}}}
REMOTE_UNLOCK = {"macs": {"box": {"host": "box-1", "unlock": True}}}

DISCOVERY = """
import json
from tools.registry import discover_builtin_tools, registry
names = discover_builtin_tools()
tools = %r
print(json.dumps({"module": "tools.lina_helper.tool" in names,
                  "registered": [t for t in tools if registry.get_entry(t) is not None]}))
"""

DEFINITIONS = """
import json
import model_tools
defs = model_tools.get_tool_definitions(enabled_toolsets=["lina_helper"], quiet_mode=True)
print(json.dumps([d["function"]["name"] for d in defs]))
"""


def run_child(code: str, home: Path, devices: dict | None = None):
    home.mkdir(exist_ok=True)
    (home / "config.yaml").write_text(yaml.safe_dump({"devices": devices} if devices else {}))
    env = {**os.environ, "HERMES_HOME": str(home)}
    result = subprocess.run([sys.executable, "-c", code], cwd=ROOT, env=env, capture_output=True, text=True,
                            encoding="utf-8", timeout=120, check=False)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout.strip().splitlines()[-1])


def test_builtin_discovery_registers_mac_tools(tmp_path):
    seen = run_child(DISCOVERY % (BASIC + UNLOCK), tmp_path / "home")
    assert seen["module"]
    assert seen["registered"] == BASIC + UNLOCK


@pytest.mark.platforms("linux")
def test_no_mac_configured_offers_no_mac_tools(tmp_path):
    assert run_child(DEFINITIONS, tmp_path / "home") == []


@pytest.mark.parametrize(("devices", "expected"), [
    (REMOTE, BASIC),
    (REMOTE_UNLOCK, BASIC + UNLOCK),
])
def test_session_tool_definitions_follow_device_list(tmp_path, devices, expected):
    assert sorted(run_child(DEFINITIONS, tmp_path / "home", devices)) == sorted(expected)
