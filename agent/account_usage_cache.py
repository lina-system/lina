"""What ``model.options`` knows about subscription usage without waiting on the network.

Usage windows come from a provider API (:func:`agent.account_usage.fetch_account_usage`), so a
picker reads this cache and asks for a background refresh instead of fetching inline. Every fetch
lands here, including the one ``session.usage`` runs after each turn, so a picker is at most one
turn or one refresh interval behind.

Slots are keyed per profile home: one process may serve many profiles, and one profile's usage
must never show in another's picker.
"""

from __future__ import annotations

import threading
import time
from contextvars import copy_context
from typing import TYPE_CHECKING, Iterable, Optional

if TYPE_CHECKING:
    from agent.account_usage import AccountUsageSnapshot

# A picker opened again within this long reuses what it has; usage windows move in minutes, not seconds.
REFRESH_AFTER_S = 120.0
# A snapshot older than this renders as state ``unknown`` instead of a confident gauge: reporting
# stale numbers as live would mislabel an account that may have recovered (or worsened) since.
SNAPSHOT_STALE_AFTER_S = 15 * 60.0

_lock = threading.Lock()
# slot key (home, provider, base_url) → snapshot
_snapshots: dict[tuple[str, str, str], AccountUsageSnapshot] = {}
# slot key → monotonic time the stored snapshot's fetch STARTED (late-fetch guard)
_started: dict[tuple[str, str, str], float] = {}
# slot key → monotonic time of the last refresh try (success or failure)
_last_try: dict[tuple[str, str, str], float] = {}
_inflight: set[tuple[str, str, str]] = set()


def _key(provider: str, base_url: Optional[str] = None) -> tuple[str, str, str]:
    from hermes_constants import hermes_home_key

    return (
        hermes_home_key(),
        str(provider or "").strip().lower(),
        str(base_url or "").strip().rstrip("/"),
    )


def has_account_usage(provider: str) -> bool:
    """Whether *provider* can report usage windows at all (a built-in fetcher or a plugin hook)."""
    from agent.account_usage import _USAGE_FETCHERS
    from providers import get_provider_profile
    from providers.base import ProviderProfile

    slug = str(provider or "").strip().lower()
    if slug in _USAGE_FETCHERS:
        return True
    profile = get_provider_profile(slug) if slug else None
    return profile is not None and type(profile).fetch_account_usage is not ProviderProfile.fetch_account_usage


def remember_account_usage(
    provider: Optional[str], snapshot: Optional[AccountUsageSnapshot],
    *, base_url: Optional[str] = None, started_monotonic: Optional[float] = None,
) -> None:
    """Land one fetch result in the provider's slot.

    A snapshot without windows is never stored: a failed or empty fetch must not erase a fresher
    snapshot. A fetch that STARTED before the freshest stored one cannot replace it either
    (``started_monotonic``), however late its response arrives.
    """
    if not provider or snapshot is None or not snapshot.windows:
        return
    started = time.monotonic() if started_monotonic is None else started_monotonic
    key = _key(provider, base_url)
    with _lock:
        if key in _started and _started[key] > started:
            return  # a fresher fetch already landed; this late result must not replace it
        _snapshots[key] = snapshot
        _started[key] = started


def cached_account_usage(provider: str, *, base_url: Optional[str] = None) -> Optional[AccountUsageSnapshot]:
    with _lock:
        return _snapshots.get(_key(provider, base_url))


def snapshot_is_stale(snapshot: Optional[AccountUsageSnapshot]) -> bool:
    """True when the snapshot is too old to render as a live gauge (the picker shows state
    ``unknown`` instead of trusting its percentages)."""
    from agent.account_usage import AccountUsageSnapshot as _Snapshot

    if not isinstance(snapshot, _Snapshot):
        return True
    try:
        age = time.time() - snapshot.fetched_at.timestamp()
    except (AttributeError, TypeError, ValueError, OSError, OverflowError):
        return True
    return age < 0 or age > SNAPSHOT_STALE_AFTER_S


def _claim_refresh(key: tuple[str, str, str], now: float) -> bool:
    """Take the refresh right for *key* unless one is inflight or tried too recently.

    A failed or empty fetch still counts as a try, so a dead credential (or a provider with no
    usage API) isn't re-asked on every picker open."""
    with _lock:
        if key in _inflight or now - _last_try.get(key, float("-inf")) < REFRESH_AFTER_S:
            return False
        _inflight.add(key)
        _last_try[key] = now
        return True


def _release_refresh(key: tuple[str, str, str]) -> None:
    with _lock:
        _inflight.discard(key)


def refresh_account_usage_async(providers: Iterable[str]) -> list[threading.Thread]:
    """Background-refresh the slot of each provider not tried within
    ``REFRESH_AFTER_S``. Returns the started threads (daemon; callers never join them)."""
    started: list[threading.Thread] = []
    now = time.monotonic()
    for provider in dict.fromkeys(providers):
        key = _key(provider)
        if not _claim_refresh(key, now):
            continue
        thread = threading.Thread(
            target=copy_context().run, args=(_refresh, provider, key),
            name="hermes-account-usage-refresh", daemon=True)
        thread.start()
        started.append(thread)
    return started


def _refresh(provider: str, key: tuple[str, str, str]) -> None:
    from agent.account_usage import fetch_account_usage

    try:
        fetch_account_usage(provider)  # remembers its own result
    finally:
        _release_refresh(key)


