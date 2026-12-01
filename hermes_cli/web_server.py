"""LINA web server: FastAPI app assembly (the app client's contract), auth/host middleware, ``start_server``.

Serves exactly what lina-app uses: ``/api/lina/*``, ``/api/plugins/kanban/work/*``, ``/api/desk``, the
sign-in routes, the app build at ``/app/`` and the ``/api/ws`` TUI socket. Route handlers live in ``web_routers/``.
Usage: ``hermes dashboard`` (``lina services start web``).
"""

import asyncio
import hmac
import logging
import os
import sys
import sysconfig

from hermes_cli.process_identity import is_desktop_owned_backend
from hermes_cli.web_server_session_token import resolve_session_token
from pathlib import Path
from typing import Optional


PROJECT_ROOT = Path(__file__).parent.parent.resolve()
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))

from hermes_cli.config import load_config
from hermes_cli.version_info import get_version_info

try:
    from fastapi import FastAPI, HTTPException, Request
    from fastapi.middleware.cors import CORSMiddleware
    from fastapi.responses import JSONResponse
except ImportError:
    # First try lazy-installing the dashboard extras. Only the user actually
    # running `hermes dashboard` needs fastapi+uvicorn; lazy install keeps
    # them out of every other install path. After install, re-import.
    try:
        from pm import ensure_import
        ensure_import("web")
        from fastapi import (
            FastAPI, HTTPException, Request,
        )
        from fastapi.middleware.cors import CORSMiddleware
        from fastapi.responses import JSONResponse
    except Exception:
        raise SystemExit(
            "Web UI requires fastapi and uvicorn.\n"
            "Run hermes pm repair, then restart Hermes."
        )

_log = logging.getLogger(__name__)


from hermes_cli.web_server_lifecycle import (
    PORT_IN_USE_EXIT_CODE,
    _dashboard_forwarded_allow_ips,
    _maybe_open_browser,
    _port_bind_conflict,
    _read_bound_port,
    _report_port_in_use,
    _start_parent_death_watchdog,
    _uvicorn_console_logging,
    _write_dashboard_ready_file,
    _write_machine_sentinel_line,
)


# Desktop `serve` only (start_server(start_mcp_discovery_after_bind=True)):
# seconds after the READY sentinel before the MCP discovery thread starts.
_DESKTOP_MCP_DISCOVERY_DELAY_S = 1.0


from hermes_cli.web_server_app import app_lifespan


app = FastAPI(title="Hermes Agent", version=get_version_info().base_version, lifespan=app_lifespan)

from hermes_cli.dashboard_auth.body_limit import AuthBodyLimitMiddleware
from hermes_cli.web_server_compression import add_compression

# Innermost of all (lina#729): it sees each reply as the route sent it, before an ``@app.middleware`` turns the body
# into a stream, so a small reply keeps its Content-Length and goes out as it is.
add_compression(app)
# Inside every gate: auth gates run before this, JSON parsing after it.
app.add_middleware(AuthBodyLimitMiddleware)


# Session token for sensitive endpoints. Resolution lives in the
# web_server_session_token sibling; it dies with the process and is injected
# into the SPA HTML so only the web UI can use it.
_SESSION_TOKEN = resolve_session_token()
_SESSION_HEADER_NAME = "X-Hermes-Session-Token"
_SSH_OWNER_NONCE: Optional[str] = None
_SSH_RUNTIME_PURELIB: Optional[tuple[str, int, int]] = None
_SSH_RUNTIME_MARKER: Optional[str] = None


def _apply_ssh_session_token(token: str) -> None:
    global _SESSION_TOKEN
    if token:
        _SESSION_TOKEN = token


def _apply_ssh_owner_nonce(nonce: Optional[str]) -> None:
    global _SSH_OWNER_NONCE, _SSH_RUNTIME_PURELIB, _SSH_RUNTIME_MARKER
    _SSH_OWNER_NONCE = nonce
    _SSH_RUNTIME_PURELIB = None
    _SSH_RUNTIME_MARKER = None
    if nonce:
        try:
            purelib = sysconfig.get_paths()["purelib"]
        except (KeyError, OSError):
            return
        # Primary identity: a marker FILE in site-packages. A replaced venv
        # loses it deterministically; pip installs leave it. A bare (dev, ino)
        # snapshot alone is NOT enough: ext4 reuses directory inodes at once,
        # so `rm -rf venv && uv venv` can land on the same inode undetected.
        try:
            marker = os.path.join(purelib, f".hermes-ssh-runtime-{nonce}")
            with open(marker, "w", encoding="utf-8") as fh:
                fh.write(f"pid={os.getpid()}\n")
            _SSH_RUNTIME_MARKER = marker
        except OSError:
            pass  # read-only site-packages — fall back to the stat snapshot
        try:
            st = os.stat(purelib)
            _SSH_RUNTIME_PURELIB = (purelib, st.st_dev, st.st_ino)
        except OSError:
            pass


def _ssh_runtime_intact() -> bool:
    if _SSH_RUNTIME_MARKER is not None:
        return os.path.isfile(_SSH_RUNTIME_MARKER)
    # Fallback (read-only site-packages): directory identity snapshot — weaker
    # (inode reuse) but catches cross-device moves and version-bump paths.
    if _SSH_RUNTIME_PURELIB is None:
        return True
    purelib, device, inode = _SSH_RUNTIME_PURELIB
    try:
        st = os.stat(purelib)
    except OSError:
        return False
    return (st.st_dev, st.st_ino) == (device, inode)


def _has_valid_session_token(request: Request) -> bool:
    """True if the request carries a valid dashboard session token.

    The dedicated header avoids collisions with reverse proxies that already use
    ``Authorization`` (Caddy ``basic_auth``); the legacy Bearer path stays for
    older dashboard bundles.
    """
    session_header = request.headers.get(_SESSION_HEADER_NAME, "")
    if session_header and hmac.compare_digest(session_header.encode(), _SESSION_TOKEN.encode()):
        return True
    auth = request.headers.get("authorization", "")
    return hmac.compare_digest(auth.encode(), f"Bearer {_SESSION_TOKEN}".encode())


def _require_token(request: Request) -> None:
    """Authorize a sensitive endpoint, raising 401 if the caller isn't allowed.

    Loopback mode (``auth_required`` False): validate the SPA-injected
    ``_SESSION_TOKEN``. Gated mode: the token is NOT injected (cookie auth), and
    ``gated_auth_middleware`` already 401'd anything without a verified
    ``request.state.session`` — requiring the absent token here would make every
    ``_require_token`` endpoint unreachable behind the gate, so defer to it.
    A verified native owner (``authenticate_native_http``) is the same-user
    principal the outer seams already accepted; local Desktop runs with no
    static token, so that principal must satisfy route-local policy too.
    Hosted plugins receive this guard's decision via private IPC and request-local
    state, not via a forwarded gateway credential or a process-wide bypass.
    """
    if (getattr(request.state, "native_http_principal", None)
            or getattr(request.state, "hosted_http_authenticated", None) is True):
        return
    if getattr(request.app.state, "auth_required", False):
        ok = getattr(request.state, "session", None) is not None
    else:
        ok = _has_valid_session_token(request)
    if not ok:
        raise HTTPException(status_code=401, detail="Unauthorized")


from hermes_cli.web_server_boundary import (  # re-exported: web_server.<name> stays the public seam
    _DESKTOP_ATTACHMENT_WS_MAX_BYTES,
    _LOOPBACK_HOST_VALUES,
    _dashboard_public_hosts,
    _desktop_loopback_auth_exempt,
    _is_accepted_host,
    public_hosts_engage_gate,
    public_url_hosts,
    should_require_auth,
)


def should_require_dashboard_auth(
    host: str,
    trusted_public_hosts: Optional[frozenset[str]] = None,
) -> bool:
    """Gate required for a non-loopback bind OR a non-loopback ``dashboard.public_url``.

    Callers may pass the already-resolved host set so startup and request
    validation share one snapshot.
    """
    if trusted_public_hosts is None:
        trusted_public_hosts = _dashboard_public_hosts()
    return should_require_auth(host) or public_hosts_engage_gate(trusted_public_hosts)


@app.middleware("http")
async def host_header_middleware(request: Request, call_next):
    """Reject requests whose Host header doesn't match the bound interface (DNS rebinding, GHSA-ppp5-vxwm-4cf7)."""
    # app.state.bound_host is set by start_server() at listen time.
    bound_host = getattr(app.state, "bound_host", None)
    if bound_host and not _is_accepted_host(
        request.headers.get("host", ""), bound_host, getattr(app.state, "trusted_public_hosts", frozenset())
    ):
        return JSONResponse(
            status_code=400,
            content={
                "detail": (
                    "Invalid Host header. Dashboard requests must use the "
                    "bound hostname or the configured public hostname."
                ),
            },
        )
    return await call_next(request)


@app.middleware("http")
async def _dashboard_auth_gate(request: Request, call_next):
    """OAuth gate — active only when start_server flags ``auth_required``; pass-through on loopback.

    Registered between host_header and auth_middleware: host check → cookie auth → token auth.
    """
    from hermes_cli.dashboard_auth.middleware import gated_auth_middleware
    return await gated_auth_middleware(request, call_next)


@app.middleware("http")
async def auth_middleware(request: Request, call_next):
    """Require the session token on all /api/ routes.

    Skipped for requests the token-auth seam already authenticated
    (``token_authenticated``) and when the OAuth gate is active — cookie auth is
    then authoritative and the loopback-only token path must not override it.
    """
    path = request.url.path
    if (
        not getattr(request.state, "token_authenticated", False)
        and not getattr(request.state, "native_http_principal", None)
        and not getattr(request.app.state, "auth_required", False)
        and path.startswith("/api/")
        and not _has_valid_session_token(request)
    ):
        return JSONResponse(status_code=401, content={"detail": "Unauthorized"})
    return await call_next(request)


@app.middleware("http")
async def _token_auth_seam(request: Request, call_next):
    """Outermost auth seam: bearer-token auth for opted-in routes (registered LAST = runs FIRST).

    A registered token route is owned here — authenticate, attach the principal
    + ``token_authenticated`` so downstream gates skip enforcement. Non-token
    routes pass through untouched.
    """
    from hermes_cli.dashboard_auth.native_http import authenticate_native_http, native_profile_scope
    from hermes_cli.dashboard_auth.token_auth import token_auth_middleware
    rejection = await authenticate_native_http(request)
    if rejection is not None:
        return rejection
    with native_profile_scope(request):
        return await token_auth_middleware(request, call_next)


# CORS: restrict to localhost origins only.  The web UI is intended to run
# locally; binding to 0.0.0.0 with allow_origins=["*"] would let any website
# read/modify config and secrets.
#
# Registered AFTER all ``@app.middleware("http")`` decorators so it is the
# *outermost* middleware (Starlette's onion: last-added runs first).
# Without this, an OPTIONS preflight from a cross-origin SPA hits the auth
# middlewares before CORS can answer, producing 401 instead of 204 + headers.
app.add_middleware(
    CORSMiddleware,
    allow_origin_regex=r"^https?://(localhost|127\.0\.0\.1)(:\d+)?$",
    allow_methods=["*"],
    allow_headers=["*"],
)



# Router mounting. ORDER IS ROUTE-MATCHING ORDER: literal paths must land before templated siblings.
from hermes_cli.web_routers import chat_ws as _chat_ws_routes, desk as _desk_routes, lina_models as _lina_models_routes

app.include_router(_lina_models_routes.router)  # /api/lina/* and /api/plugins/kanban/work/*
app.include_router(_desk_routes.router)
app.include_router(_chat_ws_routes.router)  # /api/ws: the TUI JSON-RPC socket (token, ticket, internal)

# The sign-in routes (/login, /auth/*, /api/auth/*) are always mounted; the gate middleware decides enforcement.
from hermes_cli.dashboard_auth.routes import router as _dashboard_auth_router
from hermes_cli.web_server_dashboard import mount_app

app.include_router(_dashboard_auth_router)
mount_app(app)


def _no_auth_provider_message(host: str) -> str:
    """Actionable SystemExit text for a gated bind with no registered auth provider.

    Names the exact trigger: on a loopback bind the ONLY trigger is the public URL
    (dashboard.public_url, or webapp.public_url for the gateway's Webapp listener),
    so print the offending URL and the remove-it exit.
    Bundled providers expose ``LAST_SKIP_REASON`` so an installed-but-
    unconfigured provider is not reported as merely "no providers".
    """
    skip_reasons: list[str] = []
    try:
        from plugins.dashboard_auth import nous as _nous_plugin

        if _nous_plugin.LAST_SKIP_REASON:
            skip_reasons.append(f"  • nous: {_nous_plugin.LAST_SKIP_REASON}")
    except Exception:
        pass

    # A listener that declares its own public URL (the gateway's Webapp: webapp.public_url) is
    # gated by that setting, never by dashboard.public_url.
    own_url = getattr(app.state, "listener_public_url", None)
    setting = "dashboard.public_url" if own_url is None else "webapp.public_url"
    if host in _LOOPBACK_HOST_VALUES:
        public_url = own_url or ""
        if own_url is None:
            try:
                from hermes_cli.dashboard_auth.prefix import resolve_public_url

                public_url = resolve_public_url()
            except Exception:
                pass
        gate_reason = (
            f"{setting} is set to "
            f"{public_url or '<a non-loopback URL>'} — an "
            f"operator-declared external URL engages the auth gate "
            f"even on a loopback bind"
        )
        fix_hint = (
            "If this dashboard should be LOCAL-ONLY (no reverse "
            f"proxy), remove {setting} from config.yaml "
            + ("(and unset HERMES_DASHBOARD_PUBLIC_URL) " if own_url is None else "")
            + "to restore the unauthenticated loopback mode.\n"
        )
    else:
        gate_reason = f"the auth gate engages on non-loopback binds ({host})"
        fix_hint = ""

    fix_hint += (
        "Configure an auth provider before exposing the dashboard:\n"
        "  • Password: set dashboard.basic_auth.username + "
        "password_hash in config.yaml\n"
        "    (hash with: python -c \"from "
        "plugins.dashboard_auth.basic import hash_password; "
        "print(hash_password('your-password'))\")\n"
        "  • OAuth: run `hermes dashboard register` (Nous Portal) or "
        "install a DashboardAuthProvider plugin.\n"
        "  • Deployment token: provision HERMES_DASHBOARD_SESSION_TOKEN "
        "(a literal token, or 'file:<path>' naming a secret-manager-decrypted "
        "token file) — the bundled session-token provider then authorizes "
        "bearer REST + /api/ws ?token= for token-mode clients such as the "
        "Desktop's remote-gateway 'Session token' field.\n"
        "There is no unauthenticated public-dashboard option. For "
        f"local-only use, bind 127.0.0.1 and leave {setting} "
        "unset; a configured external public URL requires auth even "
        "when a local reverse proxy reaches a loopback backend."
    )
    # Credentials exist but the bundled provider is disabled (#54489). Basic
    # auth needs a username AND a credential; a half-configured block is silent.
    try:
        from hermes_cli.config import load_config as _load_cfg
        from hermes_cli.plugins_cmd import _BASIC_AUTH_PLUGIN_KEYS

        cfg = _load_cfg()
        ba = (cfg.get("dashboard") or {}).get("basic_auth") or {}
        disabled = (cfg.get("plugins") or {}).get("disabled") or []
        has_creds = bool(ba.get("username")) and bool(ba.get("password_hash") or ba.get("password"))
        if has_creds and (set(disabled) & _BASIC_AUTH_PLUGIN_KEYS):
            fix_hint = (
                "The 'basic' dashboard-auth plugin is in "
                "plugins.disabled but dashboard.basic_auth is "
                "configured.\n"
                "Remove 'basic' from plugins.disabled (or run "
                "`hermes plugins enable basic`), then restart the "
                "dashboard.\n\n"
            ) + fix_hint
    except Exception:
        pass
    msg = (
        f"Refusing to bind dashboard to {host} — {gate_reason}, "
        f"but no auth providers are registered.\n\n"
    )
    if skip_reasons:
        msg += "Bundled providers reported these issues:\n" + "\n".join(skip_reasons) + "\n\n"
    return msg + fix_hint


def _configure_auth_gate(
    host: str,
    allow_public: bool,
    ssh_session_token: Optional[str],
    ssh_owner_nonce: Optional[str],
) -> None:
    """Resolve the trusted public hosts + auth-gate flag onto ``app.state``.

    Fails closed (``SystemExit`` with an actionable message) when the gate
    engages but no dashboard auth provider is registered.
    """
    # dashboard.public_url is also the exact Host/Origin trust declaration for
    # reverse-proxy deployments; resolved once so middleware never reloads
    # config. A non-loopback public hostname engages the gate even on a loopback
    # backend, else the SPA's local session token becomes remotely reachable.
    # A listener that declares its own public URL (``listener_public_url``: the
    # gateway's, from webapp.public_url) is judged by that one instead.
    own_url = getattr(app.state, "listener_public_url", None)
    app.state.trusted_public_hosts = (
        _dashboard_public_hosts() if own_url is None else public_url_hosts(own_url))
    # auth_required drives middleware, SPA-token injection, WS auth, the
    # startup refusal, the gate-on banner and uvicorn proxy_headers.
    if own_url is None and _desktop_loopback_auth_exempt(host, ssh_session_token, ssh_owner_nonce):
        # public_url describes the operator's PUBLIC deployment, not this
        # Desktop-owned loopback backend (#96490), which authenticates with the
        # per-spawn session token the ticket-only gate would refuse.
        app.state.auth_required = should_require_auth(host)
        _log.info(
            "Desktop-owned loopback backend: dashboard.public_url does not "
            "engage the ticket gate for this process; the public deployment "
            "keeps its own gate.",
        )
    else:
        app.state.auth_required = should_require_dashboard_auth(host, app.state.trusted_public_hosts)

    # ``--insecure`` no longer disables the gate (June 2026 hermes-0day
    # hardening); warn that it is a no-op rather than silently ignore it.
    if allow_public and host not in _LOOPBACK_HOST_VALUES:
        _log.warning(
            "--insecure no longer bypasses dashboard authentication. A "
            "non-loopback bind (%s) now ALWAYS requires an auth provider "
            "(OAuth or the bundled password provider). Configure one — see "
            "below — or bind to 127.0.0.1 and reach it over an SSH tunnel / "
            "Tailscale.", host,
        )

    if app.state.auth_required:
        # No escape hatch serves a gated dashboard without a provider.
        from hermes_cli.dashboard_auth import list_providers
        if not list_providers():
            raise SystemExit(_no_auth_provider_message(host))
        _log.info(
            "Dashboard binding to %s with auth gate enabled. Providers: %s",
            host,
            ", ".join(p.name for p in list_providers()),
        )


def _build_uvicorn_server(host: str, port: int, *, ssh_isolated: bool = False):
    """Build the uvicorn ``Config`` + ``Server`` for this bind (reads ``app.state.auth_required``).

    uvicorn.Server is driven directly (not uvicorn.run) so startup is split from
    the main loop: after startup() the socket is bound and held by uvicorn, so the
    OS-assigned port can be read with no pre-bind-then-close TOCTOU. Explicit
    taken ports are caught by the #93608 preflight probe; uvicorn's own bind
    error stays the fallback for races.
    """
    import uvicorn

    # WS keepalive ping runs ON the agent event loop; a GIL-holding worker call
    # can starve it for minutes, so uvicorn misses the pong and drops a healthy
    # local socket (#53773/#48445/#50005). The ping only detects half-open
    # connections (proxy 524, dropped tunnels), impossible on loopback where a
    # dead client sends a real FIN/RST -> WebSocketDisconnect. So: no ping on
    # loopback; non-loopback sits behind a Cloudflare Tunnel (~100s idle) and
    # keeps a config-driven cadence (dashboard.ws_ping_interval/_timeout,
    # #79635) defaulting to 20/20.
    _is_loopback = host in _LOOPBACK_HOST_VALUES
    try:
        _dash_cfg = load_config().get("dashboard") or {}
    except Exception:
        _dash_cfg = {}

    def _ws_ping_setting(key: str, default: float = 20.0) -> float:
        try:
            return float(_dash_cfg.get(key, default))
        except (TypeError, ValueError):
            return default

    # A Desktop-owned SSH-isolated backend is loopback on the SERVER, but the client sits at the far
    # end of a tunnel: the local socket stays healthy while the laptop sleeps, so only a slow WS ping
    # notices the half-open tunnel (#101626). Its client count is tracked at the ASGI boundary so
    # the idle watchdog can retire the backend once nothing is connected.
    served_app = app
    ping_interval, ping_timeout = (None, None) if _is_loopback else (
        _ws_ping_setting("ws_ping_interval"), _ws_ping_setting("ws_ping_timeout"))
    if ssh_isolated:
        from hermes_cli.web_server_idle_exit import (
            TUNNEL_WS_PING_INTERVAL_S, TUNNEL_WS_PING_TIMEOUT_S, IdleClientTracker, wrap_asgi_with_ws_tracking)
        app.state.ssh_isolated_clients = IdleClientTracker()
        served_app = wrap_asgi_with_ws_tracking(app, app.state.ssh_isolated_clients)
        ping_interval, ping_timeout = TUNNEL_WS_PING_INTERVAL_S, TUNNEL_WS_PING_TIMEOUT_S

    _uvicorn_console_logging()  # log_config=None: uvicorn's dictConfig would close every live handler
    config = uvicorn.Config(
        served_app, host=host, port=port, log_level="warning", log_config=None,
        # Off by default so _ws_client_is_allowed sees the real peer, not
        # X-Forwarded-For. Gated mode runs behind a TLS terminator and needs
        # X-Forwarded-Proto for cookie Secure flags.
        proxy_headers=bool(app.state.auth_required),
        # Loopback-only unless the operator trusts a bounded upstream proxy, so
        # spoofed X-Forwarded-* from arbitrary callers is never honoured.
        forwarded_allow_ips=_dashboard_forwarded_allow_ips(_dash_cfg),
        ws_ping_interval=ping_interval,
        ws_ping_timeout=ping_timeout,
        # Per-frame zlib on the loop buys nothing for a local client (build_listener_server); a peer
        # behind a tunnel (SSH-isolated backend, public gate) keeps it.
        ws_per_message_deflate=ssh_isolated or not _is_loopback or bool(app.state.auth_required),
        ws_max_size=_DESKTOP_ATTACHMENT_WS_MAX_BYTES,
        # Desktop sends a single SIGTERM and escalates to SIGKILL ~5s later;
        # uvicorn's default (None) waits on lingering ASGI tasks forever, so a
        # mid-turn request orphans the backend past that budget (#76244). 3s
        # leaves room for lifespan shutdown + cron_stop before the kill.
        timeout_graceful_shutdown=3,
    )
    return config, uvicorn.Server(config)


def _best_effort(what: str, fn) -> None:
    """Run a best-effort startup step; any failure (import included) is a debug line."""
    try:
        fn()
    except Exception as exc:
        _log.debug("%s skipped: %s", what, exc)


def _reclaim_host_from_orphaned_owner(role: str) -> bool:
    """True when the conflicting host owner was reaped/cleared and the claim is worth retrying.

    HELD_BY_OTHER helper for #121964. A stale record with no live owner is retracted via
    ``discard_dead_record`` (which only removes provably-gone owners); a live owner is reaped
    only when the spawn ledger proves it is a dead session's orphan. Anything else returns
    False and the caller stays observe-only. Never raises.
    """
    from gateway import host_rendezvous as hr
    from hermes_cli.process_identity import reap_orphaned_backend_owner

    try:
        owner = hr.read_record(role)
    except Exception:
        return False
    if owner is None:
        try:
            return bool(hr.discard_dead_record(role))
        except Exception:
            return False
    if owner.pid == os.getpid():
        return False  # never reap our own incarnation on a re-entrant claim
    try:
        if reap_orphaned_backend_owner(owner.pid, owner.create_time) is None:
            return False
    except Exception:
        return False
    try:
        hr.discard_dead_record(role)
    except Exception:
        pass
    return True


def _publish_host_rendezvous(host: str, port: int) -> None:
    """Publish this backend's host record: ``ROLE_SERVE`` for the machine-level owner,
    ``ROLE_DESKTOP_SERVE`` for a Desktop-owned child."""
    # Desktop-spawned backends (flag + per-spawn credential; the bare flag is inherited by every
    # Desktop shell) are loopback, random-port and per-profile. Recording one as the HOST owner
    # made a later independently supervised `dashboard --host 0.0.0.0 --port N` refuse behind
    # the private child on every restart (#119824): the attach/refuse ladder reads ROLE_SERVE
    # only. They still publish under their own role so `hermes plugins install` from a terminal
    # can reach the backend hosting the open chats on a Desktop-only box (#119644).
    from gateway import host_rendezvous as hr

    desktop_child = is_desktop_owned_backend()
    role = hr.ROLE_DESKTOP_SERVE if desktop_child else hr.ROLE_SERVE

    outcome, error = hr.claim_host_lock(role)
    if outcome is hr.HostLockOutcome.COULD_NOT_OPEN:
        _log.warning(
            "Host backend lock could not be opened (%s); this backend is not discoverable. "
            "This is NOT another backend holding it.", error)
        return
    if outcome is hr.HostLockOutcome.HELD_BY_OTHER and not desktop_child:
        # A prior backend whose session died (dead spawner, PID re-parented to init) is still
        # alive, so it still holds the flock and its record passes every staleness check: the
        # pre-#121964 code returned observe-only here forever, and every attach retried against
        # the same orphan. Reap exactly that corpse and re-claim instead.
        if _reclaim_host_from_orphaned_owner(role):
            outcome, error = hr.claim_host_lock(role)
    if outcome is hr.HostLockOutcome.HELD_BY_OTHER:
        owner = hr.read_record(role)
        if desktop_child:
            # A second pool child is Desktop's own topology, not a conflict.
            _log.debug("another Desktop backend holds the %s record (%s)", role,
                       hr.describe(owner) if owner else "owner unknown")
            return
        _log.warning(
            "Another backend already owns this host (%s); this one bound anyway "
            "(observe-only). Multiplex-only expects exactly one backend per host.",
            hr.describe(owner) if owner else "owner unknown",
        )
        return
    app.state.host_role = role
    hr.publish_record(
        role,
        host=host,
        port=port,
        profiles=hr.served_profiles(),
        # The live session token, so an attaching client of the same OS user can
        # authenticate even when the backend is gated and `GET /` withholds it.
        token=_SESSION_TOKEN,
    )
    # SIGTERM included: it is the normal stop, and it does not run atexit here.
    hr.cleanup_on_exit(role)


def _on_server_started(
    server,
    *,
    host: str,
    port: int,
    headless: bool,
    isolated: bool,
    open_browser: bool,
    initial_profile: str,
    start_mcp_discovery_after_bind: bool,
    ssh_lock_path: Optional[Path] = None,
) -> None:
    """Post-bind arming on the serving loop right after ``server.startup()``.

    Reap prior corpses, parent-death watchdog, process identity, READY
    announcement, browser open, deferred MCP discovery, loop-noise filter,
    loop heartbeat.
    """
    # Clear corpses from a previous unclean Desktop exit (crash/SIGKILL/update
    # handoff leaves an orphaned backend + its MCP subtree) before stacking a
    # new tree (EMFILE / missing tabs). The watchdog only protects *this*
    # process going forward.
    def _reap_desktop_serves() -> None:
        from hermes_cli.dashboard_procs import _reap_orphaned_desktop_local_serves

        _reap_orphaned_desktop_local_serves()

    def _reap_mcp_helpers() -> None:
        from hermes_cli.process_identity import reap_orphaned_mcp_helpers

        reap_orphaned_mcp_helpers()

    if is_desktop_owned_backend():
        _best_effort("orphan desktop-local serve reap", _reap_desktop_serves)
    # Same sweep for stdio MCP helpers (#61514): positive identity only (spawn
    # ledger + spawner provably dead); anything alive or unprovable is untouched.
    _best_effort("orphan MCP helper reap", _reap_mcp_helpers)

    # No-op for standalone `hermes serve` (no HERMES_PARENT_PID).
    _start_parent_death_watchdog()
    # SSH-isolated backends are detached from any parent on purpose (#91668); their liveness signal
    # is "does a client still hold a WebSocket" (#101626).
    if getattr(app.state, "ssh_isolated_clients", None) is not None:
        from hermes_cli.web_server_idle_exit import DEFAULT_IDLE_GRACE_S, start_idle_watchdog
        try:
            grace = float((load_config().get("dashboard") or {}).get("ssh_isolated_idle_grace_s", DEFAULT_IDLE_GRACE_S))
        except (TypeError, ValueError):
            grace = DEFAULT_IDLE_GRACE_S
        start_idle_watchdog(server, app.state.ssh_isolated_clients, grace_s=grace)
    if getattr(app.state, "ssh_isolated_clients", None) is not None or is_desktop_owned_backend():
        # The host's updater never restarts this backend (SSH-isolated: only the remote Desktop
        # client holds its token and owner nonce, #91668/#101626; Desktop-owned local serve:
        # the updater defers to the app's ledger-verified restart and the backend otherwise
        # outlives the handoff, #99859), so it retires itself (between turns) when the install
        # moves on. The retirement fence closes admission process-wide before the exit, so a
        # connected Desktop just sees its next request reconnect-respawn the backend on new code.
        from hermes_cli.web_server_skew_exit import start_code_skew_watchdog

        start_code_skew_watchdog(server)
    if getattr(app.state, "ssh_isolated_clients", None) is not None and ssh_lock_path and _SSH_OWNER_NONCE:
        # A reconnect that cannot prove this pid is its own drops the lock without signalling us
        # and spawns a new nonce (#132034); retire (between turns) once the lock names that spawn.
        from hermes_cli.web_server_owner_exit import start_owner_watchdog

        start_owner_watchdog(server, lock_path=ssh_lock_path, nonce=_SSH_OWNER_NONCE)

    actual_port = _read_bound_port(server, fallback=port)
    app.state.bound_port = actual_port

    # Positive process identity in the machine spawn ledger (+ Windows
    # kill-on-close job). Registered AFTER the bind so the entry carries the
    # ACTUAL port — what lets `hermes update` relaunch a manually-started serve
    # on its real endpoint (#63206).
    def _register_identity() -> None:
        from hermes_cli.process_identity import attach_self_to_kill_on_close_job, register_self

        register_self(
            "serve" if headless else "dashboard",
            detail={"host": host, "port": actual_port, "profile": initial_profile or "", "isolated": isolated},
        )
        attach_self_to_kill_on_close_job()

    _best_effort("process-identity registration", _register_identity)

    # Host rendezvous (multiplex-only): the host lock + record that let a SECOND `hermes serve`
    # for any profile find this process and attach instead of binding a second port. Published
    # after the bind so the record carries the real port, and beside — not instead of — the
    # spawn-ledger entry above, which Desktop's attach ladder reads.
    _best_effort("host rendezvous publish", lambda: _publish_host_rendezvous(host, actual_port))

    _write_dashboard_ready_file(actual_port)
    # Port-discovery sentinel parsed by the Desktop spawn. Written to fd 1:
    # tui_gateway.server redirects sys.stdout to stderr at import, and the
    # Desktop watches child.stdout (#96282). A headless `serve` announces the
    # neutral token FIRST and the legacy HERMES_DASHBOARD_READY one after it:
    # a packaged Desktop artifact whose parser predates the neutral token
    # (#60772) still matches the legacy sentinel, while current parsers match
    # either. The legacy `dashboard` backend keeps its own single token.
    if headless:
        _write_machine_sentinel_line(f"HERMES_BACKEND_READY port={actual_port}")
        _write_machine_sentinel_line(f"HERMES_DASHBOARD_READY port={actual_port}")
    else:
        _write_machine_sentinel_line(f"HERMES_DASHBOARD_READY port={actual_port}")
    if headless:
        # Auth-gated JSON-RPC/WS only — announce the bind, not a URL. flush:
        # a piped stdout otherwise surfaces this minutes after the sentinel.
        print(f"  Hermes backend listening on {host}:{actual_port}", flush=True)
    else:
        from hermes_cli.url_utils import format_url_host

        print(f"  LINA app → http://{format_url_host(host)}:{actual_port}/app/")
    _maybe_open_browser(host, actual_port, open_browser)

    if start_mcp_discovery_after_bind:
        # Desktop `serve`: the ~350ms `mcp` SDK import holds the GIL while the
        # renderer does its WS handshake + first hydration reads, so arm it one
        # second later when the shell is painted and idle. An agent build inside
        # that second fires the deferred start itself (wait_for_mcp_discovery).
        try:
            from hermes_cli.mcp_startup import defer_background_mcp_discovery

            defer_background_mcp_discovery(
                logger=_log,
                thread_name="dashboard-mcp-discovery",
                delay=_DESKTOP_MCP_DISCOVERY_DELAY_S,
            )
        except Exception:
            _log.debug("Deferred MCP discovery arm failed", exc_info=True)

    # Collapse the peer-hangup teardown flood (#50005): 50+ identical WinError
    # 10054 tracebacks per Desktop disconnect become one debug line.
    def _install_noise_filter() -> None:
        from tui_gateway.loop_noise import install_loop_noise_filter

        install_loop_noise_filter(asyncio.get_running_loop())

    _best_effort("loop noise filter install", _install_noise_filter)

    # Loop heartbeat watchdog (CF-1): a 2s call_later tick whose drift equals
    # any GIL stall, so a stalled-loop WS drop is diagnosable from the log.
    # call_later (not a task) dies with the loop — nothing to cancel.
    _hb_interval = 2.0
    _hb_stall_threshold = 5.0
    _hb_loop = asyncio.get_running_loop()

    def _loop_heartbeat(expected: float) -> None:
        now = _hb_loop.time()
        drift = now - expected
        if drift > _hb_stall_threshold:
            _log.warning("event loop stalled %.1fs (GIL pressure suspected)", drift)
        _hb_loop.call_later(_hb_interval, _loop_heartbeat, now + _hb_interval)

    _hb_loop.call_later(_hb_interval, _loop_heartbeat, _hb_loop.time() + _hb_interval)


def _windows_serve_loop_factory(config):
    """Loop factory for serve on Windows: always a selector loop.

    uvicorn 0.41's ``asyncio_loop_factory`` returns ProactorEventLoop on
    win32, on which uvicorn's socket stack binds-but-never-accepts (READY
    prints, then WinError 10014 accept failures, exit 1, desktop
    ECONNREFUSED — #120164, regression of #50641). A factory that already
    yields selector loops (older uvicorn, explicit ``--loop``) passes through.
    """
    factory = config.get_loop_factory()
    if factory is None or factory is asyncio.ProactorEventLoop:  # type: ignore[attr-defined]
        return asyncio.SelectorEventLoop
    return factory


def _run_serve(serve, config, host: str, port: int) -> None:
    """Drive ``serve()`` on the loop uvicorn expects.

    POSIX keeps ``asyncio.run`` (already a SelectorEventLoop / uvloop). On
    Windows ``asyncio.run`` defaults to a ProactorEventLoop, on which uvicorn
    binds a socket that never accepts (#50641), so mirror uvicorn's own runner +
    loop factory there (hand-installed selector policy for uvicorn < 0.36).
    Ctrl+C -> clean return; probe-to-bind port race -> sentinel + exit code.
    """
    runner = asyncio.run
    runner_kwargs: dict = {}
    if sys.platform == "win32":
        # Resolved FIRST; the serve call is outside this try so genuine
        # serve-time errors (port in use) propagate instead of double-running.
        try:
            from uvicorn._compat import asyncio_run as runner

            runner_kwargs = {"loop_factory": _windows_serve_loop_factory(config)}
        except Exception:
            runner = asyncio.run
            runner_kwargs = {}
            try:
                asyncio.set_event_loop_policy(
                    asyncio.WindowsSelectorEventLoopPolicy()  # type: ignore[attr-defined]
                )
            except Exception:
                pass

    # ``capture_signals()`` re-raises the captured signal after graceful
    # shutdown; console Ctrl+C lands as KeyboardInterrupt = clean exit.
    # (Re-raised SIGTERM/SIGBREAK keep their terminate disposition.)
    try:
        runner(serve(), **runner_kwargs)
    except KeyboardInterrupt:
        return
    except SystemExit as exc:
        # Probe-to-bind race (#93608): uvicorn's bind_socket() exits 1 — re-check
        # and translate a confirmed conflict into the sentinel + distinct code.
        if exc.code == 1 and _port_bind_conflict(host, port):
            _report_port_in_use(host, port)
            raise SystemExit(PORT_IN_USE_EXIT_CODE) from None
        raise


def start_server(
    host: str = "127.0.0.1",
    port: int = 9119,
    open_browser: bool = True,
    allow_public: bool = False,
    initial_profile: str = "",
    headless: bool = False,
    isolated: bool = False,
    ssh_session_token: Optional[str] = None,
    ssh_owner_nonce: Optional[str] = None,
    start_mcp_discovery_after_bind: bool = False,
    ssh_lock_path: Optional[Path] = None,
):
    """Start the web server.

    ``initial_profile`` is recorded in the spawn ledger. ``headless`` is the ``serve`` path:
    no app mount (``HERMES_SERVE_HEADLESS``).
    ``isolated`` (``--isolated``) is recorded in the spawn ledger so attach-first
    discovery never adopts this process.
    ``ssh_session_token``/``ssh_owner_nonce`` are process-local Desktop SSH
    bootstrap state, never persisted or exported to children; ``ssh_lock_path`` is the
    Desktop's ``backend.lock.json`` for that ownership slot (supersession watchdog).
    ``start_mcp_discovery_after_bind`` (Desktop ``serve``) defers MCP discovery
    until the ready sentinel is written so its SDK import can't hold the GIL
    against the pre-bind path.
    """
    from hermes_cli.update_proxy_env import restore_user_proxy_env
    restore_user_proxy_env()  # a backend an update replayed keeps the user's proxy env, not the update's
    _apply_ssh_session_token(ssh_session_token or "")
    _apply_ssh_owner_nonce(ssh_owner_nonce)

    # Dashboard-mode starts don't route through main.py's `serve` path, which
    # applies the same RLIMIT_NOFILE floor (policy in resource_limits, #81547).
    from hermes_cli.resource_limits import apply_nofile_soft_limit

    apply_nofile_soft_limit()

    import uvicorn

    try:
        from hermes_cli.nous_auth_keepalive import start_nous_auth_keepalive

        start_nous_auth_keepalive()
    except Exception as exc:
        _log.debug("Nous auth keepalive did not start: %s", exc)

    _configure_auth_gate(host, allow_public, ssh_session_token, ssh_owner_nonce)

    # host_header_middleware validates Host against this (DNS rebinding,
    # GHSA-ppp5-vxwm-4cf7).
    app.state.bound_host = host

    config, server = _build_uvicorn_server(host, port, ssh_isolated=bool(ssh_session_token))

    # Flush-on-kill guard (#94724): chaining SIGTERM/SIGINT handlers persist
    # in-memory transcripts to state.db before shutdown. Installed BEFORE
    # uvicorn's capture_signals() so uvicorn re-raises into them as the
    # "original" handlers — kills outside the serve window are covered too.
    try:
        from tui_gateway.server import install_exit_flush_signal_handlers

        install_exit_flush_signal_handlers()
    except Exception as exc:
        _log.debug("exit-flush signal handlers not installed: %s", exc)

    # #93608: uvicorn's bind_socket() would exit 1 with a bare ERROR line,
    # indistinguishable from "backend broken". Probe first so a conflict
    # surfaces as the BACKEND_PORT_IN_USE sentinel + distinct exit code.
    # ``--port 0`` is skipped by the probe.
    if _port_bind_conflict(host, port):
        _report_port_in_use(host, port)
        raise SystemExit(PORT_IN_USE_EXIT_CODE)

    # LAST boot step, deliberately. One host process serves every profile and this one can be asked
    # for any of them via ``?profile=``, so the decision is made here instead of on the first such
    # request — activation is one-way, and everything the backend had already done by then
    # (idle-reaper flushes, hosted rooms, cron) stayed on single-profile assumptions. It runs after
    # the keepalive / auth gate / uvicorn build because activation FREEZES ``os.environ`` as the
    # launch profile's credentials, and that snapshot is the only source for launch keys with no
    # ``.env`` to rebuild from (systemd ``Environment=``, ``op run``, Compose): anything injected or
    # rotated by a later boot step would otherwise be invisible for the process lifetime. No-op on a
    # single-profile host; `gateway.multiplex_profiles: false` is retired and no longer skips it.
    try:
        from tui_gateway.launch_profile_policy import activate_multi_profile_hosting_eagerly

        activate_multi_profile_hosting_eagerly()
    except Exception:
        _log.warning("eager multi-profile activation failed", exc_info=True)

    async def _serve():
        # startup split from main_loop so the bound (ephemeral) port is readable.
        if not config.loaded:
            config.load()
        server.lifespan = config.lifespan_class(config)
        with server.capture_signals():
            await server.startup()
            if server.should_exit:
                return

            _on_server_started(
                server,
                host=host,
                port=port,
                headless=headless,
                isolated=isolated,
                open_browser=open_browser,
                initial_profile=initial_profile,
                start_mcp_discovery_after_bind=start_mcp_discovery_after_bind,
                ssh_lock_path=ssh_lock_path,
            )
            if headless:
                from hermes_cli.observability.shared_metrics_startup import record_process_ready
                record_process_ready("serve_boot", background=True)

            await server.main_loop()
            if server.started:
                await server.shutdown()

    _run_serve(_serve, config, host, port)
