"""Remote Webapp access (``hermes_cli.webapp_access``, ``/api/webapp-access/*``).

Contracts: Web Access writes only the ``webapp:`` block (the own-URL mode's URL in
``webapp.public_url``), LAN access registers the LAN callback on a Nous Portal client of Web Access's
own (never the dashboard's, never in ``.env``), and nothing is written or restarted without a Nous
account to sign in with.
"""

from __future__ import annotations

import pytest

pytest.importorskip("fastapi")


@pytest.fixture()
def client(monkeypatch):
    """Native Desktop on this computer, calling the gateway's own listener as its Web Access pane
    does: one native grant per request."""
    from tests.hermes_cli.native_gateway_client import native_desktop_client

    return native_desktop_client(monkeypatch)


@pytest.fixture()
def nous(monkeypatch):
    """A signed-in Nous account; portal registration is captured (no network)."""
    from hermes_cli import webapp_access

    callbacks: list[str] = []
    monkeypatch.setattr(webapp_access, "nous_signed_in", lambda: True)
    monkeypatch.setattr(webapp_access, "_register_nous_sign_in", callbacks.append)
    monkeypatch.setattr(webapp_access, "lan_address", lambda: "192.168.1.50")
    return callbacks


@pytest.fixture(autouse=True)
def builds(monkeypatch):
    """Capture the Webapp bundle builds (``hermes_cli.webapp.prepare_webapp_renderer``) instead of
    compiling the renderer."""
    from hermes_cli import webapp

    roots: list = []

    def prepare(project_root, **_options):
        roots.append(project_root)
        return webapp.webapp_dist_dir(project_root)

    monkeypatch.setattr(webapp, "prepare_webapp_renderer", prepare)
    return roots


DASHBOARD_CLIENT = "agent:dashboard"
DASHBOARD_CALLBACK = "https://dashboard.example.test/auth/callback"
LAN_CALLBACK = "http://192.168.1.50:9120/auth/callback"


@pytest.fixture()
def portal(monkeypatch):
    """A signed-in Nous account and a fake Nous Portal (no network). Its self-hosted-client endpoint
    mints ``agent:client-N`` for a request without a known client id and, for one it knows, REPLACES
    that client's redirect URI: the worst case the real Portal may do. It already holds the
    standalone dashboard's client (``agent:dashboard``)."""
    from types import SimpleNamespace

    from hermes_cli import auth, dashboard_register, webapp_access

    clients = {DASHBOARD_CLIENT: DASHBOARD_CALLBACK}
    requests: list[dict] = []

    def register(*, access_token, portal_base_url, name, custom_redirect_uri, existing_client_id=None, timeout=15.0):
        requests.append({"portal": portal_base_url, "name": name, "callback": custom_redirect_uri,
                         "client_id": existing_client_id})
        client_id = existing_client_id if existing_client_id in clients else f"agent:client-{len(clients)}"
        clients[client_id] = custom_redirect_uri
        return {"client_id": client_id, "name": name or "kept"}

    monkeypatch.delenv("HERMES_DASHBOARD_OAUTH_CLIENT_ID", raising=False)
    monkeypatch.setenv("HERMES_DASHBOARD_PORTAL_URL", "https://portal.example.test")
    monkeypatch.setattr(dashboard_register, "_register_self_hosted_client", register)
    monkeypatch.setattr(auth, "resolve_nous_access_token", lambda: "throwaway-access-token")
    monkeypatch.setattr(webapp_access, "nous_signed_in", lambda: True)
    monkeypatch.setattr(webapp_access, "lan_address", lambda: "192.168.1.50")
    return SimpleNamespace(clients=clients, requests=requests)


def _env_bytes() -> bytes:
    from hermes_cli.config import get_env_path

    path = get_env_path()
    return path.read_bytes() if path.exists() else b""


def test_web_access_keeps_its_client_id_under_the_gateway_home_not_in_env(portal):
    """The id of Web Access's client lives in ``webapp/sign-in-registration.json`` under the gateway
    home, beside the Portal it was registered on and the callback it carries; ``.env`` gets no
    ``HERMES_DASHBOARD_OAUTH_CLIENT_ID``, so a standalone dashboard on this home finds no client it
    did not register itself."""
    import json

    from hermes_cli import webapp_access
    from hermes_cli.config import load_env
    from hermes_constants import get_hermes_home

    webapp_access.register(LAN_CALLBACK)

    record = json.loads((get_hermes_home() / "webapp" / "sign-in-registration.json").read_text(encoding="utf-8"))
    assert {key: record.get(key) for key in ("portal", "client_id", "callback")} == {
        "portal": "https://portal.example.test", "client_id": "agent:client-1", "callback": LAN_CALLBACK}
    assert "HERMES_DASHBOARD_OAUTH_CLIENT_ID" not in load_env()
    assert webapp_access.sign_in_client(get_hermes_home()) == ("agent:client-1", "https://portal.example.test")


@pytest.mark.platforms("posix")  # POSIX mode bits; a Windows home keeps its own ACL
def test_web_access_keeps_its_client_record_user_only(portal):
    import stat

    from hermes_cli import webapp_access
    from hermes_constants import get_hermes_home

    webapp_access.register(LAN_CALLBACK)
    record = get_hermes_home() / "webapp" / "sign-in-registration.json"
    assert stat.S_IMODE(record.stat().st_mode) == 0o600
    assert stat.S_IMODE(record.parent.stat().st_mode) == 0o700


def test_a_home_registered_on_the_dashboards_client_gets_its_own_at_the_next_start(portal):
    """Earlier builds of Web Access registered the Webapp's callback on the dashboard's client and
    recorded that client's id. The next Start registers a client of its own, even for the same
    callback, and leaves the dashboard's client and ``.env`` alone; until then the record names no
    client of Web Access's own, so the Webapp keeps signing in with the configured one."""
    import json

    from hermes_cli import webapp_access
    from hermes_cli.config import save_env_value
    from hermes_constants import get_hermes_home

    save_env_value("HERMES_DASHBOARD_OAUTH_CLIENT_ID", DASHBOARD_CLIENT)
    record = get_hermes_home() / "webapp" / "sign-in-registration.json"
    record.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    record.write_text(json.dumps({"portal": "https://portal.example.test", "client_id": DASHBOARD_CLIENT,
                                  "callback": LAN_CALLBACK}) + "\n", encoding="utf-8")
    env = _env_bytes()
    assert webapp_access.sign_in_client(get_hermes_home()) is None

    webapp_access.register(LAN_CALLBACK)

    assert [(r["callback"], r["client_id"]) for r in portal.requests] == [(LAN_CALLBACK, None)]
    assert portal.clients[DASHBOARD_CLIENT] == DASHBOARD_CALLBACK
    assert webapp_access.sign_in_client(get_hermes_home()) == ("agent:client-1", "https://portal.example.test")
    assert _env_bytes() == env
    webapp_access.register(LAN_CALLBACK)
    assert len(portal.requests) == 1


def test_dashboard_register_leaves_web_access_and_its_client_alone(portal):
    """``hermes dashboard register`` updates the dashboard's own client only: Web Access's client,
    its record and its next Start (which asks the Portal nothing for an unchanged callback) are
    untouched."""
    import argparse

    from hermes_cli import dashboard_register, webapp_access
    from hermes_cli.config import save_env_value
    from hermes_constants import get_hermes_home

    save_env_value("HERMES_DASHBOARD_OAUTH_CLIENT_ID", DASHBOARD_CLIENT)
    webapp_access.register(LAN_CALLBACK)
    record = (get_hermes_home() / "webapp" / "sign-in-registration.json").read_bytes()

    dashboard_register.cmd_dashboard_register(argparse.Namespace(
        name=None, redirect_uri="https://dashboard2.example.test/auth/callback", portal_url=None))

    assert portal.requests[-1]["client_id"] == DASHBOARD_CLIENT
    assert portal.clients["agent:client-1"] == LAN_CALLBACK
    assert (get_hermes_home() / "webapp" / "sign-in-registration.json").read_bytes() == record
    webapp_access.register(LAN_CALLBACK)
    assert len(portal.requests) == 2


async def _login_client_id(mount, origin: str) -> str:
    """The Portal client id the listener behind *mount* sends a browser starting Nous sign-in with."""
    from urllib.parse import parse_qs, urlsplit

    import httpx

    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=mount), base_url=origin) as browser:
        started = await browser.get("/auth/login", params={"provider": "nous"})
    assert started.status_code in {302, 307}, started.text
    location = urlsplit(started.headers["location"])
    assert f"{location.scheme}://{location.netloc}" == "https://portal.example.test"
    return parse_qs(location.query)["client_id"][0]


def _load_nous_plugin_as_discovery_does():
    """The bundled Nous sign-in plugin imported as plugin discovery imports it: from its folder under
    a module name of the loader's own (``hermes_plugins.<key>``), not as ``plugins.dashboard_auth.nous``,
    so its module-level state is not that of any other import of it."""
    import importlib.util
    from pathlib import Path

    import plugins.dashboard_auth.nous as source

    folder = Path(source.__file__).parent
    spec = importlib.util.spec_from_file_location(
        "hermes_plugins_test_f5.dashboard_auth__nous", folder / "__init__.py", submodule_search_locations=[str(folder)])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture()
def gateway_listeners(tmp_path, monkeypatch):
    """The gateway's dashboard mount over the process's dashboard app, as the gateway builds it at
    start: ``listener(webapp=True)`` is the Webapp's listener (every interface, behind sign-in), else
    the private one. ``discover()`` runs the Nous plugin's registration as plugin discovery does at
    gateway start (and on a plugin reload), on the plugin imported the way discovery imports it. The
    auth registry and the listener's sign-in client are reset before and after."""
    import types

    from gateway.run_api import GatewayDashboardMount
    from gateway.webapp_listener import WebappMount
    from hermes_cli import web_server
    from hermes_cli.dashboard_auth import clear_providers, listener_client
    from hermes_cli.dashboard_auth.registry import register_global_provider
    from hermes_constants import get_hermes_home

    for key in ("bound_host", "bound_port", "auth_required", "trusted_public_hosts"):
        monkeypatch.setattr(web_server.app.state, key, getattr(web_server.app.state, key, None), raising=False)
    for name in ("_current", "_swap"):
        monkeypatch.setattr(listener_client, name, None)
    dist = tmp_path / "dist-webapp"
    dist.mkdir()
    (dist / "index.html").write_text("<!doctype html><html><body>WEBAPP</body></html>", encoding="utf-8")
    discovery = types.SimpleNamespace(register_dashboard_auth_provider=register_global_provider)
    nous_plugin = _load_nous_plugin_as_discovery_does()

    def listener(*, webapp: bool):
        state = types.SimpleNamespace(bound_host="0.0.0.0", bound_port=9120,
                                      **({"webapp": WebappMount(dist, get_hermes_home())} if webapp else {}))
        return GatewayDashboardMount(types.SimpleNamespace(session_authority=None), state)

    clear_providers()
    yield types.SimpleNamespace(listener=listener, discover=lambda: nous_plugin.register(discovery))
    clear_providers()


@pytest.mark.parametrize("dashboard_client", [DASHBOARD_CLIENT, None])
def test_the_webapps_nous_sign_in_uses_its_own_client_and_the_dashboards_keeps_its_own(
        portal, gateway_listeners, monkeypatch, dashboard_client):
    """The gateway's Webapp listener signs browsers in to Nous with the client Web Access registered
    for it, also on a home with no dashboard client at all. The gateway's private listener mounted
    after it signs in with ``HERMES_DASHBOARD_OAUTH_CLIENT_ID`` as on main (the standalone dashboard
    reads the same setting), or offers no Nous sign-in when that is unset."""
    import asyncio

    from hermes_cli import webapp_access
    from hermes_cli.dashboard_auth import get_provider

    webapp_access.register(LAN_CALLBACK)
    if dashboard_client:
        monkeypatch.setenv("HERMES_DASHBOARD_OAUTH_CLIENT_ID", dashboard_client)
    gateway_listeners.discover()

    async def scenario():
        webapp = gateway_listeners.listener(webapp=True)
        await webapp.ensure()
        try:
            assert await _login_client_id(webapp, "http://192.168.1.50:9120") == "agent:client-1"
        finally:
            await webapp.close()
        if dashboard_client is None:
            assert get_provider("nous") is None
            return
        private = gateway_listeners.listener(webapp=False)
        await private.ensure()
        try:
            assert await _login_client_id(private, "http://192.168.1.50:9120") == DASHBOARD_CLIENT
        finally:
            await private.close()

    asyncio.run(scenario())


def test_a_plugin_reload_while_the_webapp_serves_keeps_its_own_client(portal, gateway_listeners, monkeypatch):
    """Reloading plugins re-registers the Nous provider; while the gateway serves the Webapp it
    is rebuilt on Web Access's client, not on ``HERMES_DASHBOARD_OAUTH_CLIENT_ID``."""
    import asyncio

    from hermes_cli import webapp_access

    webapp_access.register(LAN_CALLBACK)
    monkeypatch.setenv("HERMES_DASHBOARD_OAUTH_CLIENT_ID", DASHBOARD_CLIENT)
    gateway_listeners.discover()

    async def scenario():
        webapp = gateway_listeners.listener(webapp=True)
        await webapp.ensure()
        try:
            gateway_listeners.discover()
            assert await _login_client_id(webapp, "http://192.168.1.50:9120") == "agent:client-1"
        finally:
            await webapp.close()

    asyncio.run(scenario())


def test_a_disabled_nous_plugin_keeps_nous_sign_in_off_the_webapp(portal, gateway_listeners, tmp_path):
    """Web Access's client signs the Webapp in only through the Nous sign-in plugin: where
    ``plugins.disabled`` keeps that plugin from loading (discovery never registered it), the Webapp
    gets no Nous sign-in from Web Access either."""
    from gateway.webapp_listener import WebappMount, use_own_sign_in
    from hermes_cli import webapp_access
    from hermes_cli.dashboard_auth import get_provider
    from hermes_constants import get_hermes_home

    webapp_access.register(LAN_CALLBACK)

    assert use_own_sign_in(WebappMount(tmp_path, get_hermes_home())) is None
    assert get_provider("nous") is None


def test_a_webapp_without_a_web_access_client_signs_in_with_the_configured_one(portal, gateway_listeners, monkeypatch):
    """A Webapp whose Nous sign-in was set up by hand (``hermes dashboard register`` for its address,
    no Web Access Start) keeps signing in with ``HERMES_DASHBOARD_OAUTH_CLIENT_ID``."""
    import asyncio

    monkeypatch.setenv("HERMES_DASHBOARD_OAUTH_CLIENT_ID", DASHBOARD_CLIENT)
    gateway_listeners.discover()

    async def scenario():
        webapp = gateway_listeners.listener(webapp=True)
        await webapp.ensure()
        try:
            assert await _login_client_id(webapp, "http://192.168.1.50:9120") == DASHBOARD_CLIENT
        finally:
            await webapp.close()

    asyncio.run(scenario())


def test_a_gateway_older_than_the_webapp_reads_as_serving_none_until_it_restarts(monkeypatch, tmp_path):
    """A gateway that predates the Webapp answers its status with "unknown verb". It serves no Webapp,
    so Web Access reports it ``off`` with a reason that names the restart (the pane then offers
    Restart gateway), never ``unavailable``, which the pane's restart wait takes as the final answer."""
    from pathlib import Path

    from hermes_cli import webapp_access, webapp_launcher

    answer = {"ok": False, "error": "unknown verb: 'webapp-status'", "protocol": 1,
              "supported_verbs": ["identify", "session-ticket", "status"]}
    monkeypatch.setattr(webapp_launcher, "_control", lambda _home, _verb, params=None: answer)
    state = webapp_access._gateway_state(Path(tmp_path))
    assert state["state"] == "off", state
    assert webapp_launcher.RESTART_COMMAND in state["reason"]
