"""The Webapp's one-use launch tickets, which the gateway's ``webapp-launch`` control verb mints
(``gateway.webapp_listener``). The routes that redeemed them went with the web dashboard (lina#1285)."""
from __future__ import annotations

import secrets
import threading
import time

from fastapi import HTTPException

#: A sandboxed (snap/Flatpak) browser's cold start can take several seconds to reach the page.
LAUNCH_TICKET_TTL_SECONDS = 60
_MAX_WINDOW_TICKETS = 128
_ticket_lock = threading.Lock()


def _mint_handoff_ticket(state, ttl: float, *, launch: bool) -> str:
    """One-use ticket that ``/webapp/window-session`` exchanges for this start's session token. The
    store keeps ``(expiry, browser credential generation, launch)``, never the credential itself."""
    from hermes_cli import browser_credential

    now = time.monotonic()
    with _ticket_lock:
        tickets = getattr(state, "webapp_window_tickets", {})
        tickets = {key: value for key, value in tickets.items()
                   if value[0] > now and browser_credential.is_current(value[1])}
        state.webapp_window_tickets = tickets
        if len(tickets) >= _MAX_WINDOW_TICKETS:
            raise HTTPException(429, "Too many pending Webapp windows; try again shortly")
        ticket = secrets.token_urlsafe(32)
        tickets[ticket] = (now + ttl, browser_credential.generation(), launch)
    return ticket


def mint_launch_ticket(state) -> str:
    """Ticket for the browser the server opens itself: a launcher's argv carries this, not the token."""
    return _mint_handoff_ticket(state, LAUNCH_TICKET_TTL_SECONDS, launch=True)


def mint_printed_launch_ticket(state) -> str:
    """Ticket for a launch link the user opens by hand where nothing identifies the redeeming
    connection's owner (macOS, the BSDs, WSL): it spends without that check, as a window ticket does, so
    ``hermes webapp`` prints it and never passes it to a browser launcher."""
    return _mint_handoff_ticket(state, LAUNCH_TICKET_TTL_SECONDS, launch=False)
