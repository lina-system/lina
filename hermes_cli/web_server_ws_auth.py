"""The WebSocket upgrade gate (``/api/lina/events``, ``/api/ws``): the session token or a one-use ticket, and the peer and Host/Origin checks."""

import functools
import hmac
from typing import Optional

from fastapi import Request, WebSocket

from hermes_cli.web_server_boundary import (
    _GATEWAY_WS_PROTOCOL,
    _GATEWAY_WS_TICKET_PROTOCOL_PREFIX,  # re-exported for the ticket subprotocol callers
    _gateway_ws_ticket_from_subprotocol,
)


def _ws_request_view(ws: WebSocket, app) -> Request:
    """A ``Request`` facade over a ``WebSocket`` for the auth helpers.

    ``_verify_access_token`` only touches ``request.headers`` (X-Forwarded-For
    via ``client_ip``) and ``request.client`` on this path (``audit=False``,
    no cookie/redirect work), and ``webapp_sign_in.token_works_alone`` reads
    ``request.app.state``, so a lightweight stand-in carrying *app* avoids
    constructing a real ASGI request inside the upgrade. ``scan_session_providers``
    itself never sees the request — only the provider callbacks do.
    ``webapp_sign_in.token_works_alone`` reads the listener's state from *app*.
    """
    from fastapi import Request

    return Request({
        "type": "http",
        "app": app,
        "headers": [(k.lower().encode("latin-1"), v.encode("latin-1"))
                    for k, v in getattr(ws.headers, "items", dict)()],
        "client": (ws.client.host, 0) if ws.client else None,
        "server": None,
        "scheme": "ws",
        "method": "GET",
        "path": ws.url.path,
        "query_string": b"",
        "root_path": "",
    })


def _ws_auth_reason(ws: WebSocket, *, allow_internal: bool = False,
                    socket: Optional[str] = None) -> tuple[Optional[str], str]:
    """Validate WS-upgrade auth; return ``(reason, credential)``.

    ``reason`` is None when accepted, else a short token (``no_credential``,
    ``token_mismatch``, ``ticket_invalid``, ``internal_invalid``);
    ``credential`` names what was presented so the accept path can log *how*.
    *socket* names the route's socket for its own tickets (``web_session_sockets.GATEWAY_SOCKET``,
    ``HOST_TERMINAL_SOCKET`` or one of ``AUDIO_SOCKETS``): a ticket minted for
    one socket opens no other, and the host terminal opens only with its own ticket.

    Loopback / ``--insecure``: legacy ``?token=`` (constant-time compared); on the
    gateway's Webapp a one-use socket ticket first (``/api/webapp/socket-ticket``).
    Gated: ``?ticket=`` (browser-minted, single-use, 30s TTL) or ``?internal=``
    (process-lifetime, multi-use, only for server-spawned WS clients so the PTY
    child can reconnect; never injected into the SPA; on the gateway's Webapp it
    opens only the sockets that pass *allow_internal*), or ``?token=`` holding a
    user session access token (verified against the dashboard auth session
    providers — the same ``verify_session`` seam the native bearer REST leg
    uses — e.g. a token-mode Remote desktop connection; on the gateway's Webapp
    only a token that listener gave a native app's sign-in, as for the bearer
    header, ``webapp_sign_in.token_works_alone``). The legacy in-process
    ``_SESSION_TOKEN`` is rejected in gated mode: a leaked ``_SESSION_TOKEN``
    must not grant access.

    Either mode: a local Desktop (no static token) presents the private one-use
    ``X-Hermes-Gateway-Ticket`` grant its REST calls use (``authenticate_native_ws``).
    A socket that sends that header is judged by it alone: on a core socket
    (``/api/ws``, ``/api/pty``, the audio streams) the grant is refused
    (``native_invalid``) even when a valid ``token`` query credential rides along.
    That is intended; only the plugin WebSocket gate accepts the grant. The audio
    streams instead take the ``interactive`` grant of the Desktop's ``/api/ws`` dial,
    in its gateway subprotocol (``redeem_audio_ws``), stamped on ``_hermes_native_grant``.
    """
    from hermes_cli.dashboard_auth.native_http import HEADER, authenticate_native_ws, redeem_audio_ws
    from hermes_cli.web_server import _SESSION_TOKEN, app
    from hermes_cli.browser_credential import generation_of
    from hermes_cli.web_session_sockets import OWN_TICKET_SOCKETS, track
    auth_required = bool(getattr(app.state, "auth_required", False))
    # The Webapp's own rules (socket tickets on the loopback gate, the server's credential only where
    # its spawned clients dial) apply on its listener; the standalone dashboard and serve keep main's.
    webapp = getattr(app.state, "ui_surface", None) == "webapp"
    if socket in OWN_TICKET_SOCKETS:
        # No standing credential (the session token, a native grant, a login's access token) opens it.
        reject = functools.partial(_audit_ws_rejection, ws) if auth_required else _ignore_rejection
        return _consume_ws_ticket(ws, reject, socket, auth_required=auth_required) or ("no_credential", "none")
    if HEADER in ws.headers:
        grant = authenticate_native_ws(ws)
        if grant is None:
            return "native_invalid", "native"
        ws._hermes_auth_identity = {"user_id": grant["subject"], "provider": "local"}
        return None, "native"
    grant = redeem_audio_ws(ws)
    if grant is not None:
        ws._hermes_auth_identity = {"user_id": grant["subject"], "provider": "local"}
        ws._hermes_native_grant = grant
        ws._hermes_ws_subprotocol = _GATEWAY_WS_PROTOCOL
        return None, "native"
    if auth_required:
        # Lazy import — keeps this function importable in test harnesses
        # that don't bring in the dashboard_auth layer.
        from hermes_cli.dashboard_auth.audit import AuditEvent, audit_log
        from hermes_cli.dashboard_auth.ws_tickets import TicketInvalid, consume_internal_credential

        _reject = functools.partial(_audit_ws_rejection, ws)

        def _stamp_identity(info) -> None:
            # Server-minted {user_id, provider} stamped onto the WS object is the
            # sole identity authority downstream (gateway transport / controller
            # registration); a client can never supply it through RPC params.
            # Only identity fields are carried — bookkeeping such as
            # ``minted_at`` is not part of the identity contract.
            ws._hermes_auth_identity = {
                "user_id": info.get("user_id"), "provider": info.get("provider")}
            if info.get("issuer"):
                ws._hermes_auth_identity["issuer"] = info["issuer"]

        internal = ws.query_params.get("internal", "")
        if internal:
            if webapp and not allow_internal:
                _reject("internal: endpoint not allowed")
                return "internal_not_allowed", "internal"
            try:
                _stamp_identity(consume_internal_credential(internal))
                return None, "internal"
            except TicketInvalid as exc:
                _reject(f"internal: {exc}")
                return "internal_invalid", "internal"

        consumed = _consume_ws_ticket(ws, _reject, socket, auth_required=True)
        if consumed is not None:
            return consumed

        # A user session access token (``?token=``) is verified against the
        # dashboard auth session providers — the SAME ``verify_session`` seam
        # the native bearer REST leg uses (``_verify_access_token``). A
        # token-mode Remote desktop connection bakes its stored session token
        # into the WS URL (buildGatewayWsUrl), so before this leg existed the
        # only credentials gated mode accepted were browser-minted tickets and
        # the WS upgrade 403'd forever. The legacy in-process
        # ``_SESSION_TOKEN`` never reaches this check: gated mode falls
        # through to the explicit rejection below (leaked-constant safety),
        # and a provider-verified token is accepted on identity merit. On the
        # gateway's Webapp it follows the bearer header's rule: only a token this
        # listener gave a native app's sign-in works on its own, so a browser
        # login's tokens work only as its cookies, which sign-out ends.
        token = ws.query_params.get("token", "")
        if token:
            from hermes_cli import webapp_sign_in
            from hermes_cli.dashboard_auth.base import ProviderError
            from hermes_cli.dashboard_auth.middleware import _verify_access_token

            view = _ws_request_view(ws, app)
            try:
                # On the gateway's Webapp a browser login's tokens work only as its cookies, which
                # sign-out ends; only a token this listener gave a native app's sign-in works alone.
                session = (_verify_access_token(view, access_token=token, audit=False)
                           if webapp_sign_in.token_works_alone(view, token) else None)
            except ProviderError as exc:
                # All providers unreachable (IDP outage) — reject without
                # crashing the upgrade; the REST bearer leg answers 503, and
                # the WS accept path has no status channel, only close codes.
                _reject(f"session token verify unavailable: {exc}")
                return "token_unavailable", "token"
            if session is not None:
                _stamp_identity({
                    "user_id": getattr(session, "user_id", None),
                    "provider": getattr(session, "provider", None),
                })
                audit_log(
                    AuditEvent.TOKEN_AUTH_SUCCESS,
                    provider=getattr(session, "provider", None),
                    user_id=getattr(session, "user_id", None),
                    ip=(ws.client.host if ws.client else ""),
                    path=ws.url.path,
                )
                return None, "token"
            audit_log(
                AuditEvent.TOKEN_AUTH_FAILURE,
                reason="session_token_invalid",
                ip=(ws.client.host if ws.client else ""),
                path=ws.url.path,
            )
            return "token_invalid", "token"

        return "no_credential", "none"

    # Loopback: on the Webapp a one-use ticket ``/api/webapp/socket-ticket`` minted for the
    # session-token owner (its sockets on this same origin), else the legacy ``?token=``.
    consumed = _consume_ws_ticket(ws, _ignore_rejection, socket) if webapp else None
    if consumed is not None:
        return consumed
    token = ws.query_params.get("token", "")
    if not token:
        return "no_credential", "none"
    if hmac.compare_digest(token.encode(), _SESSION_TOKEN.encode()):
        track(ws, generation_of(token))
        return None, "token"
    return "token_mismatch", "token"


def _ignore_rejection(reason: str) -> None:
    """The loopback gate keeps no audit record of a refused credential."""


def _audit_ws_rejection(ws: WebSocket, reason: str) -> None:
    """The gated gate's audit record of a refused upgrade credential."""
    from hermes_cli.dashboard_auth.audit import AuditEvent, audit_log
    audit_log(AuditEvent.WS_TICKET_REJECTED, reason=reason, ip=(ws.client.host if ws.client else ""),
              path=ws.url.path)


def _consume_ws_ticket(ws: WebSocket, reject, socket: Optional[str] = None, *,
                       auth_required: bool = False) -> Optional[tuple[Optional[str], str]]:
    """A one-use ticket offered as the ``hermes-gateway-ticket.`` subprotocol or ``?ticket=``:
    ``(reason, credential)`` once judged, or None when the upgrade presents none. An accepted ticket
    stamps the server-minted identity onto the socket; the client never supplies it through RPC
    params. *socket* is the route's socket (``web_session_sockets.ticket_refusal``); a socket a
    session-token ticket, or a Webapp login's ticket, opens is tracked so signing out closes it."""
    from hermes_cli.dashboard_auth.ws_tickets import TicketInvalid, consume_ticket
    from hermes_cli.web_session_sockets import admitted_with, ticket_refusal, track
    protocol_ticket, protocol_reason = _gateway_ws_ticket_from_subprotocol(ws)
    if protocol_reason == "invalid":
        return "ticket_invalid", "ticket-subprotocol"
    ticket = protocol_ticket or ws.query_params.get("ticket", "")
    if not ticket:
        return None
    try:
        info = consume_ticket(ticket)
    except TicketInvalid as exc:
        reject(str(exc))
        return "ticket_invalid", "ticket"
    refusal = ticket_refusal(info, socket, auth_required=auth_required)
    if refusal is not None:
        reject(refusal)
        return "ticket_invalid", "ticket"
    if info.get("provider") == "bot-desktop":
        # A display ticket admits one RFB bridge on /api/display/ws (a watch-only capability handed
        # to a screen viewer); it must not double as a login here.
        reject("display ticket presented as a gateway login")
        return "ticket_invalid", "ticket"
    # Only identity fields are carried; bookkeeping such as ``minted_at`` is not part of it.
    ws._hermes_auth_identity = {"user_id": info.get("user_id"), "provider": info.get("provider")}
    if info.get("issuer"):
        ws._hermes_auth_identity["issuer"] = info["issuer"]
    if info.get("profile_home"):
        ws._hermes_ticket_profile_home = info["profile_home"]
    if (admitted := admitted_with(info)) is not None:
        track(ws, admitted)
    if not protocol_ticket:
        return None, "ticket"
    # Select only the stable public protocol during accept. The ticket-bearing protocol is a
    # credential and must never be reflected back to the browser or retained after admission.
    ws._hermes_ws_subprotocol = _GATEWAY_WS_PROTOCOL
    return None, "ticket-subprotocol"


def _ws_auth_ok(ws: WebSocket, *, allow_internal: bool = False, socket: Optional[str] = None) -> bool:
    """True when the WS-upgrade credential is accepted. See _ws_auth_reason."""
    return _ws_auth_reason(ws, allow_internal=allow_internal, socket=socket)[0] is None


def _ws_client_reason(ws: WebSocket) -> Optional[str]:
    """Return a rejection reason token for the peer IP, or None when allowed
    (:func:`hermes_cli.web_server_boundary.ws_client_reason` on the dashboard app state)."""
    from hermes_cli.web_server import app
    from hermes_cli.web_server_boundary import ws_client_reason
    return ws_client_reason(ws, app.state)


def _ws_client_is_allowed(ws: WebSocket) -> bool:
    """True when the peer IP passes :func:`_ws_client_reason`."""
    return _ws_client_reason(ws) is None


def _ws_host_origin_reason(ws: WebSocket) -> Optional[str]:
    """Return ``host_mismatch …`` / ``origin_mismatch …``, or None when allowed
    (:func:`hermes_cli.web_server_boundary.ws_host_origin_reason` on the dashboard app state)."""
    from hermes_cli.web_server import app
    from hermes_cli.web_server_boundary import ws_host_origin_reason
    return ws_host_origin_reason(ws, app.state)


def _ws_host_origin_is_allowed(ws: WebSocket) -> bool:
    """True when the upgrade passes the dashboard Host/Origin guard."""
    return _ws_host_origin_reason(ws) is None


def _ws_request_is_allowed(ws: WebSocket) -> bool:
    """Return True when the WebSocket upgrade matches dashboard boundaries."""
    return _ws_host_origin_is_allowed(ws) and _ws_client_is_allowed(ws)
