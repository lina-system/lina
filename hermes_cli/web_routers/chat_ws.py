"""``/api/ws``: the TUI JSON-RPC socket for clients that authenticate with the session token (``?token=``), a
one-use ticket (``?ticket=``) or the internal credential. The Rust turn host and token-mode clients dial it; the
gateway's native ticketed ``/api/ws`` (``gateway/run_api.py``) hands every other upgrade to this route."""

import asyncio
import contextlib
from typing import Optional

from fastapi import APIRouter, WebSocket

from hermes_cli.web_server_ws_auth import _ws_auth_ok, _ws_request_is_allowed
from hermes_cli.web_session_sockets import GATEWAY_SOCKET

router = APIRouter()


async def _close_unless_sidecar_allowed(ws: WebSocket, *, allow_internal: bool = False,
                                        socket: Optional[str] = None) -> bool:
    """Pre-accept gate: 4401 on bad auth, 4403 when the request isn't allowed."""
    if not _ws_auth_ok(ws, allow_internal=allow_internal, socket=socket):
        await ws.close(code=4401)
        return False
    if not _ws_request_is_allowed(ws):
        await ws.close(code=4403)
        return False
    return True


def _authority_for_ticket_home(authority, home: str):
    """The authority serving *home*: *authority* itself for its own home, else the served sibling,
    or None when this process does not serve it."""
    from pathlib import Path

    from gateway.session_authorities import authority_for_home
    if Path(authority.profile_id).resolve() == Path(home).resolve():
        return authority
    return authority_for_home(getattr(authority, 'runner', None), home)


@router.websocket("/api/ws")
async def gateway_ws(ws: WebSocket) -> None:
    if not await _close_unless_sidecar_allowed(ws, allow_internal=True, socket=GATEWAY_SOCKET):
        return
    from hermes_cli.mcp_startup import start_deferred_mcp_discovery_now
    from tui_gateway.ws import handle_ws

    # First chat client of a standalone server: fire the discovery armed at boot (no-op otherwise). Off-loop: the
    # first act is a config read + the ~350 ms `mcp` SDK import.
    await asyncio.to_thread(start_deferred_mcp_discovery_now)

    # The authenticated identity (ticket / internal credential) stamped by _ws_auth_reason becomes the identity
    # authority for session ownership and relay authorship. None on the legacy token path.
    identity = getattr(ws, "_hermes_auth_identity", None)
    authority = getattr(ws.app.state, "session_authority", None)
    if authority is not None and identity is None:
        # The upgrade gate above has already verified the legacy token. Do not infer owner permissions from an
        # identityless connection downstream.
        identity = {'user_id': 'legacy-token-owner', 'provider': 'session-token',
                    'profile_id': authority.profile_id, 'instance_id': authority.instance_id,
                    'capabilities': ['session:create', 'session:read', 'session:submit',
                                     'session:control', 'session:approve', 'session:respond']}
    if identity is not None:
        # The gate authorizes the whole host, so its socket may select any served sibling too.
        identity = {**identity, 'profile_scope': 'host'}
    ticket_home = getattr(ws, "_hermes_ticket_profile_home", None)
    served = authority
    if ticket_home and authority is None:
        # Only the gateway mints a profile-bound ticket, and it unbinds its authority while the listener stops:
        # serving the launch profile now would answer the tab for the wrong one.
        await ws.close(code=1013)
        return
    if ticket_home and identity is not None:
        # A ticket that names its profile binds the socket to that home's authority, as a native ticket does
        # (``gateway/run_api.py``), so a request that names no profile is answered for that profile.
        served = _authority_for_ticket_home(authority, ticket_home)
        if served is None:
            await ws.close(code=4403)
            return
        ws.scope['hermes.session_authority'] = served
        identity = {**identity, 'profile_id': served.profile_id, 'instance_id': served.instance_id}
    # The socket runs in the served profile's scope, as a native ticket's does: legacy handlers (billing, usage,
    # subscription) read that profile's secrets with no scope of their own, and a multiplexed gateway refuses an
    # unscoped read.
    profile_scope = contextlib.nullcontext()
    if served is not None:
        from gateway.session_authorities import owner_scope
        profile_scope = owner_scope(served)
    with profile_scope:
        await handle_ws(
            ws,
            auth_identity=identity,
            operator=True,  # The upgrade gate above has verified this operator.
            subprotocol=getattr(ws, "_hermes_ws_subprotocol", None),
        )
