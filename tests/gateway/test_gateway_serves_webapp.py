"""The gateway's own listener serves the browser-hosted Desktop when ``webapp.enabled`` is on.

With it on, the dashboard mount takes the Webapp surface and the browser credential is the one kept in
the gateway home (so it survives a restart). The launcher's
link comes over the control socket, on this host's launch path and on that of macOS and the BSDs (taken
here on any host), where the link is printed for the user to open by hand; signing out replaces the
credential, while native clients stay connected. With it off, the listener is main's private one: no
Webapp surface, no credential file, no launch link.
"""
import json
from pathlib import Path
import socket
import subprocess
import sys

import pytest

from tests.gateway.fixtures.local_recovery_probe import child_env


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def _run(tmp_path, mode, platform="this platform"):
    root = Path(__file__).resolve().parents[2]
    home, user, dist = tmp_path / "state", tmp_path / "user", tmp_path / "dist-webapp"
    for path in (home, user, dist):
        path.mkdir()
    (dist / "index.html").write_text("<!doctype html><html><body>WEBAPP_BUNDLE</body></html>", encoding="utf-8")
    port = _free_port()
    env = child_env()
    env.update(HOME=str(user), USERPROFILE=str(user), HERMES_HOME=str(home), PYTHONPATH=str(root),
               PYTHONUNBUFFERED="1")
    result = subprocess.run(
        [sys.executable, str(root / "tests/gateway/fixtures/webapp_listener_peer.py"), mode, str(port), str(dist),
         platform],
        cwd=root, env=env, capture_output=True, text=True, timeout=120, check=False)
    receipt = home / "receipt.json"
    assert result.returncode == 0, result.stdout + result.stderr + (receipt.read_text() if receipt.exists() else "")
    return port, json.loads(receipt.read_text())


# Every check runs on this host's launch path and on that of macOS and the BSDs, where nothing tells who
# owns the browser's connection and the launch link is printed for the user to open by hand.
@pytest.fixture(scope="module", params=["this platform", "macos"])
def webapp_on(request, tmp_path_factory):
    return _run(tmp_path_factory.mktemp("webapp-on"), "on", request.param)


@pytest.fixture(scope="module")
def webapp_off(tmp_path_factory):
    return _run(tmp_path_factory.mktemp("webapp-off"), "off")


def test_the_listener_binds_the_configured_port_and_native_clients_dial_it(webapp_on):
    port, report = webapp_on
    assert report["api_origin"] == f"http://127.0.0.1:{port}"


def test_the_browser_credential_survives_a_gateway_restart(webapp_on):
    _, report = webapp_on
    assert report["session_token_is_seeded"] is True
    assert report["surface"] == "webapp"


def test_the_control_socket_gives_a_launch_link(webapp_on):
    port, report = webapp_on
    assert report["status"] == {"state": "serving", "url": f"http://127.0.0.1:{port}", "reason": None}
    assert (report["launch_ok"], report["launch_page"]) == (True, True)
    # Marked private (printed, never handed to a browser launcher) exactly where the platform cannot
    # check who redeems it.
    assert report["launch_private"] is report["launch_printed_for_the_user"]


def test_signing_out_cuts_off_the_old_browser_credential_and_keeps_native_clients(webapp_on):
    _, report = webapp_on
    assert report["sign_out_ok"] is True
    assert report["old_credential_status"] == 401
    assert report["token_file_rotated"] is True
    assert report["native_answers_after_sign_out"] is True


def test_without_the_webapp_the_listener_stays_mains_private_one(webapp_off):
    _, report = webapp_off
    assert report["surface"] != "webapp"
    assert report["token_file"] is False
    assert report["status"] == {"state": "off", "url": None, "reason": None}
