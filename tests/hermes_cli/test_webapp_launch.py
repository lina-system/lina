"""The private launch ticket crosses a browser launcher's argv, so only the server user may spend it.

Minting the link and opening the browser belong to whatever launches the Webapp; these tests cover
the handoff route the ticket is spent at (``/webapp/window-session``).
"""
import pytest


@pytest.mark.parametrize("platform", ["darwin", "freebsd14", "openbsd7", "sunos5"])
def test_where_no_peer_check_exists_a_launch_ticket_is_never_spent(platform):
    """macOS and the other Unixes show every process's argv to all local users by default and Hermes
    cannot tell who owns a loopback connection there. So the launcher prints a link for the user to
    open by hand rather than passing a launch ticket to a browser launcher, and a launch ticket is
    never spent. The platform is passed in as data; the marked tests below run each host's own path."""
    from gateway import webapp_listener

    assert webapp_listener._one_use_links_work(platform=platform) is False


def test_windows_spends_a_launch_ticket_without_a_peer_check():
    """Windows does not show a process's command line to other standard users (reading it needs a
    handle the process's DACL grants only its own user, SYSTEM and elevated administrators), so the
    ticket in the browser launcher's argv stays the user's own, as the stored credential does. The
    platform is passed in as data."""
    from gateway import webapp_listener

    assert webapp_listener._one_use_links_work(platform="win32") is True


@pytest.mark.platforms("macos")
def test_on_macos_the_launch_link_is_printed_and_spends_without_a_peer_check(tmp_path, monkeypatch):
    """On macOS nothing identifies who owns the browser's connection: ``hermes webapp`` gets a link
    marked private, to print for the user to open by hand, and it spends without the peer check."""
    _client, link = _launch_link(tmp_path, monkeypatch)
    assert link["private"] is True


def _launch_link(tmp_path, monkeypatch):
    """The loopback Webapp of a gateway serving *tmp_path*, and the ``webapp-launch`` answer its control
    socket gives ``hermes webapp``."""
    import json
    from types import SimpleNamespace

    from fastapi.testclient import TestClient

    from gateway.control_socket import GatewayControlServer
    from gateway.webapp_listener import register_control_verbs
    from hermes_cli import web_server as server

    home = tmp_path / ".hermes"
    home.mkdir()
    monkeypatch.setattr(server.app.state, "ui_surface", "webapp", raising=False)
    monkeypatch.setattr(server.app.state, "auth_required", False, raising=False)
    monkeypatch.setattr(server.app.state, "bound_host", "127.0.0.1", raising=False)
    monkeypatch.setattr(server.app.state, "webapp_window_tickets", {}, raising=False)
    monkeypatch.setattr(server, "_SESSION_TOKEN", "a" * 43)
    runner = SimpleNamespace(session_control_server=GatewayControlServer(home),
                             webapp_status={"state": "serving", "url": "http://127.0.0.1:9120", "reason": None},
                             session_api=SimpleNamespace(app=SimpleNamespace(web=server)))
    register_control_verbs(runner, home)
    raw = json.dumps({"protocol": 1, "verb": "webapp-launch", "id": 1, "params": {}}).encode()
    answer = json.loads(runner.session_control_server.handle_request_line(raw, "same-user"))
    assert answer["ok"], answer
    return TestClient(server.app, base_url="http://127.0.0.1"), answer["result"]


@pytest.mark.platforms("linux")
def test_under_wsl_the_launch_link_is_printed_and_the_windows_browser_spends_it(tmp_path, monkeypatch):
    """Under WSL2 the Windows browser reaches the gateway's loopback port through WSL's localhost relay,
    so inside Linux its connection belongs to root (uid 0, measured live), and any Windows account can
    reach that port. Nothing identifies the user's own browser, so, as on macOS, ``hermes webapp`` gets
    a link marked private, to print for the user to open by hand, and that link spends without the
    peer check instead of being refused every time."""
    monkeypatch.setattr("hermes_constants.is_wsl", lambda: True)
    _client, link = _launch_link(tmp_path, monkeypatch)
    assert link["private"] is True


@pytest.mark.platforms("linux")
def test_native_linux_keeps_the_peer_check_on_the_launch_link(tmp_path, monkeypatch):
    """Outside WSL, Linux names the owner of the browser's loopback connection: ``hermes webapp`` opens
    the link itself, and a connection another user owns cannot spend it."""
    monkeypatch.setattr("hermes_constants.is_wsl", lambda: False)
    _client, link = _launch_link(tmp_path, monkeypatch)
    assert link["private"] is False
