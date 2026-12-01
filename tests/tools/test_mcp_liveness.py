from __future__ import annotations

import json
import sys

from hermes_platform import declaration

def _decl(tmp_path, *, min_version=None):
    executable = tmp_path / "example-app"
    executable.write_text("fixture", encoding="utf-8")
    raw = {sys.platform: {"presence": "executable", "location": str(executable)}}
    requires = {"app": True}
    if min_version is not None:
        raw[sys.platform]["version"] = {"kind": "plist" if sys.platform == "darwin" else "none"}
        requires["min_version"] = min_version
    return declaration.parse_declaration("Example App", raw, requires, where="test")

def test_hydrated_error_shape_for_registered_declaration(tmp_path, monkeypatch):
    from tools import mcp_tool, mcp_tool_discovery, mcp_tool_handlers

    decl = _decl(tmp_path)
    declaration.register("example-server", decl)
    monkeypatch.setattr(mcp_tool_discovery, "_get_connected_server_for_call", lambda name: None)
    monkeypatch.setattr(mcp_tool, "_bump_server_error", lambda name, **kwargs: None)
    try:
        server, error = mcp_tool_handlers._acquire_call_server("example-server", 0)
    finally:
        declaration.unregister("example-server")
    payload = json.loads(error)
    assert server is None
    assert payload["server"] == "example-server"
    # Static liveness cannot observe the app, so it must not claim the app is not
    # running: the honest state is the missing MCP connection (#119975).
    assert payload["state"] == "hermes_not_connected"
    assert payload["app"]["name"] == "Example App"
    assert payload["user_action"]
    assert payload["retry"] == "after_user_action"

def test_static_liveness_cannot_claim_the_app_is_not_running(tmp_path, monkeypatch):
    """Static/unknown liveness kinds have no app probe, so their honest state is the missing
    connection — not a verdict that an app they cannot see is stopped (#119975)."""
    from tools import mcp_liveness

    decl = _decl(tmp_path)
    declaration.register("example-server", decl)
    try:
        current = mcp_liveness.status("example-server")
    finally:
        declaration.unregister("example-server")

    assert current is not None
    assert current.state == "hermes_not_connected"
    sentence = mcp_liveness.describe(decl, current.availability, current.state)
    assert "MCP connection is missing" in sentence
    assert "is not running" not in sentence

def test_gpu_requirement_hides_a_connected_server_and_says_which_gpu(monkeypatch):
    """A connected server whose `requires.gpu` the host misses is not offered, and its status is a
    state the Plugins tab can carry, with a sentence that names the GPU instead of "Install <app>"."""
    from hermes_platform.host import facts
    from tools import mcp_liveness, mcp_tool_handlers

    monkeypatch.setattr(facts, "gpu_class", lambda: "intel")
    decl = declaration.parse_declaration("RTX Tool", None, {"gpu": "nvidia"}, where="test")
    declaration.register("example-server", decl)
    try:
        offerable = mcp_tool_handlers._declared_app_offerable("example-server")
        current = mcp_liveness.status("example-server")
    finally:
        declaration.unregister("example-server")

    assert offerable is False
    assert current is not None and current.state == "unsupported_gpu"
    assert current.retry == "never_here"
    sentence = mcp_liveness.describe(decl, current.availability, current.state)
    assert "an NVIDIA GPU" in sentence and "Install" not in sentence


def test_describe_prefers_the_plugin_title_over_the_server_slug(tmp_path):
    """The Plugins tab knows the plugin's catalog title; the sentence should name the app by
    it instead of the declaration's slug (#119975)."""
    from tools import mcp_liveness

    decl = _decl(tmp_path)
    sentence = mcp_liveness.describe(decl, None, "hermes_not_connected", display_name="Example Tools")
    assert sentence.startswith("Example Tools")
    assert "Example App" not in sentence
    assert "MCP connection is missing" in sentence
