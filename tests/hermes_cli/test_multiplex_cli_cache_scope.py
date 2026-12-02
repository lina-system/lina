"""Multiplexed gateway: hermes_cli's process-wide caches must not hand profile A's value to profile B.

Every test builds two real profile homes (config.yaml / .env / cache files that differ), warms a
cache under ``set_hermes_home_override(A)`` and reads under B. Only the HTTP transport is canned —
its payload depends on the Authorization header or URL so a leaked entry is observable.
"""

from __future__ import annotations

import io
import itertools
import json

import httpx
import pytest

from agent.secret_scope import build_profile_secret_scope, reset_secret_scope, set_secret_scope
from hermes_constants import get_hermes_home, reset_hermes_home_override, set_hermes_home_override


class _Resp(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


def _json_resp(payload) -> _Resp:
    return _Resp(json.dumps(payload).encode())


class _Scoped:
    """Run a block as one profile's multiplexed turn (home override + its .env secret scope)."""

    def __init__(self, home):
        self.home = home

    def __enter__(self):
        self._t = set_hermes_home_override(self.home)
        self._s = set_secret_scope(build_profile_secret_scope(self.home))
        return self

    def __exit__(self, *a):
        reset_secret_scope(self._s)
        reset_hermes_home_override(self._t)


@pytest.fixture
def homes(tmp_path, monkeypatch):
    a = tmp_path / "hermes"
    b = a / "profiles" / "B"
    for home in (a, b):
        (home / "cache").mkdir(parents=True)
    monkeypatch.setenv("HERMES_HOME", str(a))
    for var in ("DEEPINFRA_API_KEY", "DEEPINFRA_BASE_URL", "NOUS_INFERENCE_BASE_URL"):
        monkeypatch.delenv(var, raising=False)
    return a, b


def test_deepinfra_catalog_is_fetched_with_each_profiles_key(homes, monkeypatch):
    a, b = homes
    (a / ".env").write_text("DEEPINFRA_API_KEY=key-A\n", encoding="utf-8")
    (b / ".env").write_text("DEEPINFRA_API_KEY=key-B\n", encoding="utf-8")
    from hermes_cli import models

    monkeypatch.setattr(models, "_deepinfra_catalog_cache", {})
    monkeypatch.setattr(models, "_deepinfra_catalog_neg_cache", {})

    def transport(req, *, timeout, **kw):
        who = req.headers.get("Authorization", "").rsplit("-", 1)[-1] or "anon"
        return _json_resp({"data": [{"id": f"di/model-{who}", "metadata": {"tags": ["chat"]}}]})

    monkeypatch.setattr(models, "_urlopen_model_catalog_request", transport)
    with _Scoped(a):
        assert models.deepinfra_model_ids("chat") == ["di/model-A"]
    with _Scoped(b):
        assert models.deepinfra_model_ids("chat") == ["di/model-B"]


def test_banner_skills_are_the_routed_profiles(homes):
    a, b = homes
    from hermes_cli import banner

    for home, tag in ((a, "a"), (b, "b")):
        skill = home / "skills" / f"skill_{tag}"
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(f"---\nname: skill_{tag}\ndescription: {tag}\n---\nbody\n", encoding="utf-8")
    banner._available_skills_cache = None
    try:
        with _Scoped(a):
            assert sorted(itertools.chain.from_iterable(banner.get_available_skills().values())) == ["skill_a"]
        with _Scoped(b):
            assert sorted(itertools.chain.from_iterable(banner.get_available_skills().values())) == ["skill_b"]
    finally:
        banner._available_skills_cache = None


def test_failed_guest_mint_only_suppresses_that_profile(homes, monkeypatch, tmp_path):
    a, b = homes
    monkeypatch.setenv("HERMES_SHARED_AUTH_DIR", str(tmp_path / "shared"))
    import hermes_cli.anon_auth as anon
    from hermes_cli import auth_nous

    anon.reset_mint_memo_for_tests()
    status = {"code": 429}
    attempts: list[str] = []

    def client(timeout_seconds, verify):
        def handler(request):
            attempts.append(str(get_hermes_home()))
            if status["code"] == 429:
                return httpx.Response(429, json={"error": "rate"})
            return httpx.Response(201, json={"token": "anon_b", "user_id": "u", "org_id": "o"})
        return httpx.Client(transport=httpx.MockTransport(handler))

    monkeypatch.setattr(auth_nous, "_nous_http_client", client)
    with _Scoped(a), pytest.raises(Exception):
        anon.ensure_portal_identity(explicit=True, timeout_seconds=1)
    assert attempts == [str(a)]
    status["code"] = 201
    with _Scoped(b):
        assert anon.ensure_portal_identity(explicit=True, timeout_seconds=1) is not None
    assert attempts[-1] == str(b)


def test_active_skin_is_per_profile_and_leaves_launch_slot_alone(homes):
    a, b = homes
    from hermes_cli import skin_engine

    (a / "config.yaml").write_text("display:\n  skin: ares\n", encoding="utf-8")
    (b / "config.yaml").write_text("display:\n  skin: mono\n", encoding="utf-8")
    skin_engine._active_skin = None
    skin_engine._active_skin_name = "default"
    getattr(skin_engine, "_active_skin_by_home", {}).clear()
    try:
        with _Scoped(a):
            skin_engine.init_skin_from_config({"display": {"skin": "ares"}})
            assert skin_engine.get_active_skin().name == "ares"
        with _Scoped(b):
            assert skin_engine.get_active_skin().name == "mono"  # B's own display.skin, never A's
        with _Scoped(a):
            assert skin_engine.get_active_skin().name == "ares"
        assert skin_engine.get_active_skin_name() == "default"  # routed turns never touch the launch slot
    finally:
        skin_engine._active_skin = None
        skin_engine._active_skin_name = "default"
        getattr(skin_engine, "_active_skin_by_home", {}).clear()
