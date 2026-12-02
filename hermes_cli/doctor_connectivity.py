"""API connectivity probes for ``hermes doctor`` (split out of ``doctor.py``).

Every probe is a pure function: one HTTP/SDK call returning a ``ProbeResult`` with the row(s) to
print and issue strings to append. No printing inside workers — the caller prints in submission order.
"""

from __future__ import annotations

import concurrent.futures
import errno
import functools
import os
import socket
from typing import NamedTuple
from urllib.parse import urlsplit

from hermes_cli.colors import Colors, color
from hermes_cli.version_info import hermes_user_agent
from hermes_constants import OPENROUTER_MODELS_URL
from utils import normalize_proxy_env_vars

_APIKEY_PROVIDERS_CACHE: list | None = None


class ProbeResult(NamedTuple):
    label: str
    lines: list  # [(glyph, label, detail)]
    issues: list


_GLYPH = {"ok": ("✓", Colors.GREEN), "warn": ("⚠", Colors.YELLOW), "fail": ("✗", Colors.RED)}


def _row(name: str, status: str, detail: str = "", issues: list | None = None, label: str | None = None) -> ProbeResult:
    glyph, col = _GLYPH[status]
    return ProbeResult(name, [(color(glyph, col), name if label is None else label, color(detail, Colors.DIM) if detail else "")],
                       list(issues or []))


def _skip(name: str) -> ProbeResult:
    return ProbeResult(name, [], [])


def _build_apikey_providers_list() -> list:
    """Build the API-key provider health-check list once and cache it: one row per ProviderProfile with
    auth_type="api_key" (magpie). Tuple format: (name, env_vars, default_url, base_env, supports_models_endpoint)."""
    _static = []
    try:
        from providers import list_providers
        from providers.base import ProviderProfile as _PP
        for _pp in list_providers():
            if not isinstance(_pp, _PP) or _pp.auth_type != "api_key" or not _pp.env_vars:
                continue
            _label = _pp.display_name or _pp.name
            # Key vars vs base-URL vars: the first found value goes out as Authorization: Bearer, never a URL.
            _is_url = lambda v: v.endswith("_BASE_URL") or v.endswith("_URL")
            _key_vars = tuple(v for v in _pp.env_vars if not _is_url(v))
            if not _key_vars:
                continue
            _base_var = next((v for v in _pp.env_vars if _is_url(v)), None)
            _models_url = (_pp.models_url or (_pp.base_url.rstrip("/") + "/models")) if _pp.base_url else None
            _static.append((_label, _key_vars, _models_url, _base_var, getattr(_pp, "supports_health_check", True)))
    except Exception:
        pass
    return _static


def _probe_apikey_provider(pname, env_vars, default_url, base_env, supports_health_check) -> ProbeResult:
    key = next((k for k in (os.getenv(ev, "") for ev in env_vars) if k), "")
    if not key:
        return _skip(pname)
    label = pname.ljust(20)
    if not supports_health_check:
        return _row(pname, "ok", "(key configured)", label=label)
    try:
        import httpx
        url, headers = _apikey_request(key, base_env, default_url)
        r = httpx.get(url, headers=headers, timeout=10)
    except Exception as e:
        return _row(pname, "warn", f"({e})", label=label)
    if r.status_code == 401:
        return _row(pname, "fail", "(invalid API key)", [f"Check {env_vars[0]} in .env"], label=label)
    return _row(pname, "ok", label=label) if r.status_code == 200 else _row(pname, "warn", f"(HTTP {r.status_code})", label=label)


def _apikey_request(key: str, base_env, default_url) -> tuple:
    """(models URL, headers) for a generic Bearer-auth probe."""
    base = os.getenv(base_env, "") if base_env else ""
    url = (base.rstrip("/") + "/models") if base else default_url
    return url, {"Authorization": f"Bearer {key}", "User-Agent": hermes_user_agent()}


def _load_network_config() -> dict:
    try:
        from hermes_cli.config import load_config_readonly
        net = (load_config_readonly() or {}).get("network")
    except Exception:
        return {}
    return net if isinstance(net, dict) else {}


def _tcp_connect(sockaddr, timeout: float) -> None:
    """Open + close one IPv6 TCP connection; raises OSError (TimeoutError on a dead route)."""
    with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as sock:
        sock.settimeout(timeout)
        sock.connect(sockaddr)


_IPV6_PROBE_TIMEOUT = 2.0


def _probe_ipv6_path() -> ProbeResult:
    """Dead-IPv6-route detector (#114265): an advertised AAAA path that only times out makes every
    serial connect burn its full timeout before IPv4 answers. Name the remedy instead of stalling."""
    name = "IPv6 route"
    if _load_network_config().get("force_ipv4"):
        return _skip(name)  # IPv6 is never dialled
    host = urlsplit(OPENROUTER_MODELS_URL).hostname
    try:
        infos = socket.getaddrinfo(host, 443, socket.AF_INET6, socket.SOCK_STREAM)
    except OSError:
        infos = []
    if not infos:
        return _skip(name)  # no AAAA record / no IPv6 resolver: nothing to test
    try:
        _tcp_connect(infos[0][4], _IPV6_PROBE_TIMEOUT)
    except TimeoutError:
        remedy = "set `network.force_ipv4: true` in config.yaml (or fix the IPv6 route)"
        return _row(name, "warn", f"(IPv6 route to {host} advertised but dead: connect timed out after "
                    f"{_IPV6_PROBE_TIMEOUT:g}s — {remedy})",
                    [f"Dead IPv6 route: every IPv6-first connect stalls before IPv4 answers. Fix: {remedy}"])
    except OSError as e:
        if e.errno in (errno.ENETUNREACH, errno.EHOSTUNREACH, errno.EADDRNOTAVAIL):
            return _row(name, "ok", "(no IPv6 route — IPv4 only)")  # fails fast, so no stall
    return _row(name, "ok", f"(IPv6 path to {host} reachable)")  # refused/reset also prove a live path


# /rate_limit is reachable by EVERY token type and does not count against the quota. /user answers
# 403 "Resource not accessible by integration" for App installation tokens (the GITHUB_TOKEN every
# Actions job exports), which would paint a valid token red.
GITHUB_API_PROBE_URL = "https://api.github.com/rate_limit"


def _probe_github_token() -> ProbeResult:
    """Validate a configured ``GITHUB_TOKEN``/``GH_TOKEN`` against api.github.com (#115257).

    A dead PAT in ``.env`` used to fail every git-auth clone with a message that never named the
    token; the resolver now falls through to the gh CLI, and this row tells the user WHICH file
    still carries the stale token so they can remove it.
    """
    name = "GitHub token"
    from hermes_cli.config import get_env_value, load_env
    var = next((v for v in ("GITHUB_TOKEN", "GH_TOKEN") if get_env_value(v)), None)
    if var is None:
        return _skip(name)  # the Skills Hub section already reports gh-CLI / no-token state
    from hermes_cli.doctor import _DHH
    where = f"{_DHH}/.env" if var in load_env() else "the environment"
    try:
        import httpx
        r = httpx.get(GITHUB_API_PROBE_URL, timeout=10, headers={
            "Authorization": f"Bearer {get_env_value(var)}", "User-Agent": hermes_user_agent(),
            "Accept": "application/vnd.github+json"})
    except Exception as e:
        return _row(name, "fail", f"({e})", ["Check network connectivity"])
    if r.status_code == 200:
        return _row(name, "ok", f"({var} from {where} accepted by api.github.com)")
    if r.status_code == 401:
        return _row(name, "fail", f"({var} in {where} rejected by api.github.com — expired or revoked)",
                    [f"{var} in {where} is expired or revoked: remove it (gh CLI login is used instead) or paste a fresh token"])
    return _row(name, "fail", f"(HTTP {r.status_code} from api.github.com)")


def build_probes() -> list:
    """(label, callable) pairs in display order."""
    global _APIKEY_PROVIDERS_CACHE
    if _APIKEY_PROVIDERS_CACHE is None:
        _APIKEY_PROVIDERS_CACHE = _build_apikey_providers_list()
    return [
        ("IPv6 route", _probe_ipv6_path),
        # functools.partial binds each row's args so every callable keeps its own provider.
        *((row[0], functools.partial(_probe_apikey_provider, *row)) for row in _APIKEY_PROVIDERS_CACHE),
        ("GitHub token", _probe_github_token),
    ]


def run_probes(probes: list) -> list:
    """Run every probe in a thread pool; results in submission order.

    Probes are independent HTTP calls; parallel collapses the section to roughly the slowest single
    probe without changing the output.
    """
    normalize_proxy_env_vars()  # a bracketed-IPv6 NO_PROXY entry ([::1], Clash Verge/mihomo) makes every bare
    # trust_env client a probe builds raise InvalidURL at construction (#118159) — sanitize once, before any
    # worker runs, so no probe ever reports "(Invalid port: :1])" as provider downtime.
    # 8 workers is plenty — each probe is one HTTP call plus a TLS handshake.
    with concurrent.futures.ThreadPoolExecutor(max_workers=8, thread_name_prefix="doctor-probe") as ex:
        return [f.result() for f in [ex.submit(fn) for _, fn in probes]]
