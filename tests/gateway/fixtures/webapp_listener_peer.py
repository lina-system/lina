"""Start the gateway listener with the Webapp on or off; report what a browser and a native client get.

Run as ``python webapp_listener_peer.py on|off <port> <dist> [macos]`` with an isolated ``HERMES_HOME``;
``macos`` takes the launch path of macOS and the BSDs (the printed link) on any host. Writes
``receipt.json`` there (the gateway redirects stdout). No external inference: the model points at a closed
port and no turn is submitted.
"""
import asyncio
import json
import os
from pathlib import Path
import sys
import traceback

SEEDED_TOKEN = "seeded-browser-credential-from-an-earlier-0"  # 43 URL-safe characters


def follow_launch_path(runner, home, platform: str) -> bool:
    """Have this gateway take *platform*'s launch path and say whether its launch links are checked.
    ``macos`` takes the path of macOS and the BSDs, where nothing identifies who owns the browser's
    connection: the gateway is told so through ``register_control_verbs(links_checked=False)``, and its
    link is printed for the user to open by hand. Anything else keeps the host's own path."""
    from gateway import webapp_listener

    if platform == "macos":
        webapp_listener.register_control_verbs(runner, home, links_checked=False)
        return False
    return webapp_listener._one_use_links_work()


async def native_across_sign_out(runner, ask):
    """A native client's session socket, open across a sign-out."""
    from websockets.asyncio.client import connect

    from gateway.runtime_bootstrap import TicketStore
    from tests.gateway.fixtures.local_recovery_probe import rpc

    authority = runner.session_authority
    runner.session_ticket_store = TicketStore("webapp-listener", frozenset({authority.profile_id}))
    native_ticket = runner.session_ticket_store.mint(
        profile_id=authority.profile_id, subject="fixture-same-user", purpose="interactive")
    report = {}
    async with connect(f"{runner.session_api.api_origin.replace('http:', 'ws:')}/api/ws",
                       subprotocols=["hermes-gateway-v1", f"hermes-gateway-ticket.{native_ticket}"]) as native:
        report["sign_out_ok"] = ask("webapp-sign-out")["ok"]
        report["native_answers_after_sign_out"] = "result" in await rpc(native, "session.list")
    return report


async def probe(mode, port, dist, platform):
    import httpx

    from gateway.control_socket import GatewayControlServer
    from gateway.run import GatewayRunner
    from gateway.run_api import stop_gateway_api
    from gateway.run_runtime import start_gateway_runtime_api
    from gateway.session_authority import initialize_session_authority
    from gateway.webapp_listener import TOKEN_PATH
    import hermes_cli.webapp

    home = Path(os.environ["HERMES_HOME"])
    webapp_block = f"webapp:\n  enabled: true\n  port: {port}\n" if mode == "on" else ""
    (home / "config.yaml").write_text(
        "gateway:\n  multiplex_profiles: false\nmodel:\n  provider: custom\n  default: no-inference\n"
        "  base_url: http://127.0.0.1:1/v1\nauxiliary:\n  title_generation:\n    enabled: false\n" + webapp_block)
    if mode == "on":
        # Seeded user-only, as the gateway writes it: a stored token other users can read is replaced.
        (home / TOKEN_PATH).parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        (home / TOKEN_PATH).write_text(SEEDED_TOKEN + "\n", encoding="utf-8")
        (home / TOKEN_PATH).chmod(0o600)
    hermes_cli.webapp.webapp_dist_dir = lambda _root: Path(dist)  # the built bundle, without a build
    runner = GatewayRunner()
    runner.session_control_server = GatewayControlServer(home)  # verbs only; not listening
    # Set by the gateway bootstrap, which this fixture skips; the gateway is up.
    runner.session_runtime_descriptor = {"runtime_protocol": 1, "state": "ready", "capabilities": [],
                                         "served_profiles": []}
    await initialize_session_authority(runner, profile_id=str(home), instance_id="webapp-listener")
    await start_gateway_runtime_api(runner)
    links_checked = follow_launch_path(runner, home, platform)
    api = runner.session_api
    from hermes_cli import web_server

    def ask(verb):
        raw = json.dumps({"protocol": 1, "verb": verb, "id": 1, "params": {}}).encode()
        return json.loads(runner.session_control_server.handle_request_line(raw, "fixture-same-user"))

    report = {"api_origin": api.api_origin, "status": ask("webapp-status").get("result")}
    origin = api.api_origin
    try:
        async with httpx.AsyncClient(base_url=origin, timeout=20) as client:
            report["surface"] = getattr(web_server.app.state, "ui_surface", None)
            report["session_token_is_seeded"] = web_server._SESSION_TOKEN == SEEDED_TOKEN
            report["token_file"] = (home / TOKEN_PATH).exists()
            launched = ask("webapp-launch")
            report["launch_ok"] = launched["ok"]
            if launched["ok"]:
                url = launched["result"]["url"]
                report["launch_page"] = url.split("#", 1)[0] == origin + "/webapp/launch"
                report["launch_private"] = launched["result"]["private"]
                report["launch_printed_for_the_user"] = not links_checked
                report.update(await native_across_sign_out(runner, ask))
                stale = await client.get("/api/desk", headers={"X-Hermes-Session-Token": SEEDED_TOKEN})
                report["old_credential_status"] = stale.status_code
                report["token_file_rotated"] = (home / TOKEN_PATH).read_text().strip() not in {"", SEEDED_TOKEN}
    finally:
        await stop_gateway_api(api)
    return report


def main():
    receipt = Path(os.environ["HERMES_HOME"]) / "receipt.json"
    try:
        receipt.write_text(json.dumps(asyncio.run(probe(
            sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else "this platform"))))
    except BaseException:
        receipt.write_text(json.dumps({"error": traceback.format_exc()}))
        raise SystemExit(1)


if __name__ == "__main__":
    main()
