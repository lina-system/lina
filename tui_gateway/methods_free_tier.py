"""Nous free-tier (connectors guest) JSON-RPC handlers. ``free_tier.status`` answers from the
auth store with zero network and zero side effects. ``free_tier.challenge_result`` records a presentation hint for the pending attempt; the
backend still exchanges with the portal to determine whether the credential is cleared.
Bodies are rebound onto server.py's globals (method_ctx.bind_module) and reference them bare.
"""

import logging

from .method_ctx import HandlerRegistry, bind_module

logger = logging.getLogger(__name__)
_registry = HandlerRegistry()
method = _registry.method
_profile_scoped = _registry.profile_scoped


@method("free_tier.status")
@_profile_scoped
def _(rid, params: dict) -> dict:
    """``{has_guest, label}`` for the focused profile. ``connector_nudge_due_in``: seconds until the
    sign-in offer for a guest that has connected an app is due (install-wide,
    ``hermes_cli.free_tier_offer``); absent when none is pending.

    A pure read: an identity is never created as a side effect of polling this (NS-845 Q1.2)."""
    try:
        from hermes_cli import anon_auth
        payload = {"has_guest": anon_auth.has_guest(), "label": anon_auth.FREE_TIER_LABEL}
        from hermes_cli import free_tier_offer
        if (due_in := free_tier_offer.offer_due_in(free_tier_offer.CONNECTOR)) is not None:
            payload["connector_nudge_due_in"] = due_in
        # A browser challenge the account service is waiting on (``anon_challenge``): the same
        # payload the ``free_tier.challenge`` event carried, for a client that connected after it.
        from hermes_cli import anon_challenge
        challenge = anon_challenge.pending_challenge()
        if challenge:
            payload["challenge"] = challenge
        return _ok(rid, payload)
    except Exception as e:
        return _err(rid, 5090, str(e))


@method("free_tier.claim_nudge")
@_profile_scoped
def _(rid, params: dict) -> dict:
    """Claim the due sign-in offer of ``kind`` (``connector``). Claim before showing,
    so two windows never both show it: ``claimed`` is true for exactly one caller each time an offer
    comes due."""
    try:
        from hermes_cli import free_tier_offer
        return _ok(rid, {"claimed": bool(free_tier_offer.claim_offer(params.get("kind") or free_tier_offer.CONNECTOR))})
    except Exception as e:  # the RPC boundary: report it, never crash the dispatcher
        logger.warning("free_tier.claim_nudge failed", exc_info=True)
        return _err(rid, 5093, str(e))


@method("free_tier.challenge_result")
@_profile_scoped
def _(rid, params: dict) -> dict:
    from hermes_cli.anon_challenge import record_host_outcome
    return _ok(rid, {"accepted": record_host_outcome(params["url"], params.get("attempt", 0), params["outcome"])})


def register(server) -> None:
    bind_module(globals(), server, skip=("_",))
