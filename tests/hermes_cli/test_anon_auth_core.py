"""Nous free tier core: identity lifecycle, token-acquisition seam, routing pin, opt-out.

Behaviour contracts on the public seams (``ensure_portal_identity``, ``resolve_provider``,
``resolve_runtime_provider``, ``normalize_model_for_provider``), driven through a fake portal so
the wire contract is exercised, never mocked away.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

from hermes_cli import anon_auth
from hermes_cli.auth import _load_auth_store, resolve_provider
from tests.hermes_cli.anon_portal import install_portal, make_jwt as _jwt


@pytest.fixture
def portal(monkeypatch, tmp_path):
    return install_portal(monkeypatch, tmp_path)


def _write_config(monkeypatch, **nous):
    home = Path(os.environ["HERMES_HOME"])
    (home / "config.yaml").write_text("nous:\n" + "".join(f"  {k}: {str(v).lower()}\n" for k, v in nous.items()))
    from hermes_cli import config as cfg_mod
    for attr in ("_config_cache", "_cached_config"):
        if hasattr(cfg_mod, attr):
            monkeypatch.setattr(cfg_mod, attr, None, raising=False)


def _shared_store(tmp_path) -> dict:
    p = tmp_path / "shared-store" / "nous_auth.json"
    return json.loads(p.read_text()) if p.exists() else {}


class TestIdentityLifecycle:
    def test_connector_guest_mints_once_and_never_carries_inference(self, portal, tmp_path):
        """``ensure_portal_identity(explicit=True)`` (the connector creator) mints one guest, shared
        through the store, and it never answers the resolver."""
        state = anon_auth.ensure_portal_identity(explicit=True)
        assert anon_auth.is_guest_state(state)
        assert "refresh_token" not in state
        store = _load_auth_store()
        assert "active_provider" not in store
        with pytest.raises(anon_auth.AuthError):
            resolve_provider("auto")
        assert anon_auth.is_guest_state(store["providers"]["nous"])
        assert _shared_store(tmp_path).get("anon_token") == state["anon_token"]
        assert portal.minted == 1
        # Second call: identity exists, zero network.
        before = len(portal.calls)
        assert anon_auth.ensure_portal_identity(explicit=True)["anon_token"] == state["anon_token"]
        assert len(portal.calls) == before

    def test_second_profile_under_same_root_adopts_from_shared_store(self, portal, tmp_path, monkeypatch):
        first = anon_auth.ensure_portal_identity(explicit=True)
        other_home = tmp_path / "profiles" / "two"
        other_home.mkdir(parents=True)
        monkeypatch.setenv("HERMES_HOME", str(other_home))
        before = len(portal.calls)
        second = anon_auth.ensure_portal_identity(explicit=True)
        assert second["anon_token"] == first["anon_token"]
        assert len(portal.calls) == before, "adoption must not touch the network"
        assert portal.minted == 1

    def test_gate_closed_persists_nothing_and_raises_gate_code(self, portal):
        portal.gate_closed = True
        with pytest.raises(anon_auth.AuthError) as exc:
            anon_auth.ensure_portal_identity(explicit=True)
        assert exc.value.code == "anon_gate_closed"
        assert "nous" not in _load_auth_store().get("providers", {})
        # A process tries once: later bootstrap sites must not hit the portal again.
        assert anon_auth.ensure_portal_identity(explicit=True) is None
        assert [p for _, p in portal.calls].count("/api/anonymous/create") == 1

    def test_opt_out_bool_disables_everything(self, portal, monkeypatch):
        _write_config(monkeypatch, guest=False)
        assert anon_auth.ensure_portal_identity(explicit=True) is None
        assert portal.calls == []
        with pytest.raises(anon_auth.AuthError):
            resolve_provider("auto")

class TestExplicitProvision:
    """``ensure_portal_identity(explicit=True)`` is the creator on the connectors path. It mints once;
    every later caller adopts that identity through the shared store, so two callers never create two
    identities. ``nous.guest: false`` still wins."""

    def test_guest_off_beats_an_explicit_provision(self, portal, monkeypatch):
        _write_config(monkeypatch, guest=False)
        assert anon_auth.ensure_portal_identity(explicit=True) is None
        assert portal.minted == 0

    @pytest.mark.parametrize("raw, body", [
        ("true", {"preview_full_connectors": True}),
        ("1", {"preview_full_connectors": True}),
        ("false", {"preview_full_connectors": False}),
        ("0", {"preview_full_connectors": False}),
        (None, {}),
        ("yes", {}),
    ])
    def test_preview_full_connectors_rides_the_create_call(self, portal, monkeypatch, raw, body):
        """The cohort reaches the account service on the one call that creates the account, as a
        real boolean. "1" and "true" turn it on, "0" and "false" off; an unrecognised value leaves the
        body empty (the service default)."""
        if raw is None:
            monkeypatch.delenv(anon_auth.PREVIEW_FULL_CONNECTORS_ENV, raising=False)
        else:
            monkeypatch.setenv(anon_auth.PREVIEW_FULL_CONNECTORS_ENV, raw)
        anon_auth.ensure_portal_identity(explicit=True)
        assert portal.create_requests == [body]


class TestTokenAcquisitionSeam:
    def test_tool_gateway_token_path_reexchanges(self, portal):
        anon_auth.ensure_portal_identity(explicit=True)
        from hermes_cli.auth import _auth_store_lock, _save_auth_store, resolve_nous_access_token
        with _auth_store_lock():
            store = _load_auth_store()
            store["providers"]["nous"]["expires_at"] = "2000-01-01T00:00:00+00:00"
            _save_auth_store(store)
        portal.calls.clear()
        token = resolve_nous_access_token()
        assert token
        assert [p for _, p in portal.calls] == ["/api/anonymous/token"]


class TestLogout:
    def test_logout_with_only_free_tier_is_a_true_noop(self, portal):
        from types import SimpleNamespace
        from hermes_cli.auth import _auth_file_path, logout_command
        anon_auth.ensure_portal_identity(explicit=True)
        before = _auth_file_path().read_bytes()
        logout_command(SimpleNamespace(provider=None))
        assert _auth_file_path().read_bytes() == before

    def test_logout_of_real_account_clears_shared_store(self, portal, tmp_path):
        from types import SimpleNamespace
        from hermes_cli.auth import logout_command
        from hermes_cli.auth_nous import persist_nous_credentials
        persist_nous_credentials({"access_token": _jwt(client_id="hermes-cli", account_tier="free"),
                                  "refresh_token": "rt-1", "expires_at": "2030-01-01T00:00:00+00:00",
                                  "auth_method": "oauth_device_code"})
        assert _shared_store(tmp_path).get("refresh_token") == "rt-1"
        logout_command(SimpleNamespace(provider="nous"))
        assert _shared_store(tmp_path) == {}
        assert "nous" not in _load_auth_store().get("providers", {})


class TestBootstrapNeverCreates:
    """``free_tier_bootstrap.run_bootstrap`` only records who carries inference: it never mints.
    The connectors path is the creator; every other site is a read."""

    def _fresh(self):
        from hermes_cli import free_tier_bootstrap as fb
        fb.reset_for_tests()
        return fb

    def test_bootstrap_on_a_fresh_machine_mints_nothing(self, portal, monkeypatch):
        from tests.hermes_cli.anon_portal import as_local_desktop_backend
        as_local_desktop_backend(monkeypatch)
        record = self._fresh().run_bootstrap(announce=False)
        assert record.has_identity is False
        assert portal.calls == [], "boot never reaches the portal"

    def test_own_key_keeps_inference_and_a_connector_guest_stays_off_active_provider(self, portal, monkeypatch):
        anon_auth.ensure_portal_identity(explicit=True)
        monkeypatch.setenv("OPENROUTER_API_KEY", "sk-or-own-key")
        record = self._fresh().run_bootstrap(announce=False)
        assert record.other_providers is True and record.has_identity is True
        assert record.inference_provider == "openrouter"
        assert _load_auth_store().get("active_provider") != "nous"
        assert portal.minted == 1

    def test_reads_never_mint(self, portal, monkeypatch):
        """status, provider resolution and the connector bearer are reads: with no identity they
        answer 'nothing' and touch no network."""
        from tools.managed_tool_gateway import read_nous_access_token
        assert read_nous_access_token() is None
        with pytest.raises(anon_auth.AuthError):
            resolve_provider("auto")
        from hermes_cli.main import _has_any_provider_configured
        _has_any_provider_configured()
        assert not anon_auth.has_guest()
        assert portal.calls == [], "no read path may reach the portal"
        with pytest.raises(ValueError):
            anon_auth.ensure_portal_identity(explicit=False)

class TestIdentityOfRecordIsTheSharedStore:
    def test_stale_profile_guest_adopts_a_newer_shared_account(self, portal, tmp_path):
        anon_auth.ensure_portal_identity(explicit=True)
        # A sibling profile signed in: the shared store now holds a real account.
        from hermes_cli.auth_nous import _write_shared_nous_state
        _write_shared_nous_state({"access_token": _jwt(client_id="hermes-cli", account_tier="free"),
                                  "refresh_token": "rt-sibling", "expires_at": "2030-01-01T00:00:00+00:00",
                                  "auth_method": "oauth_device_code"}, renewal=False)
        state = anon_auth.ensure_portal_identity(explicit=True)
        assert not anon_auth.is_guest_state(state)
        assert state["refresh_token"] == "rt-sibling"
        assert _load_auth_store()["providers"]["nous"]["refresh_token"] == "rt-sibling"
        assert _shared_store(tmp_path)["refresh_token"] == "rt-sibling", "the profile must never overwrite the shared account"

    def test_clearing_a_dead_guest_leaves_a_sibling_identity_alone(self, portal, tmp_path):
        anon_auth.ensure_portal_identity(explicit=True)
        from hermes_cli.auth_nous import _write_shared_nous_state
        _write_shared_nous_state({"access_token": _jwt(client_id="hermes-cli"), "refresh_token": "rt-sibling",
                                  "expires_at": "2030-01-01T00:00:00+00:00", "auth_method": "oauth_device_code"},
                                 renewal=False)
        anon_auth.clear_dead_guest("test")
        assert "nous" not in _load_auth_store().get("providers", {})
        assert _shared_store(tmp_path)["refresh_token"] == "rt-sibling"

    def test_lock_order_is_profile_then_shared(self, portal, monkeypatch):
        order = []
        from hermes_cli import auth as auth_mod, auth_nous
        real_profile, real_shared = auth_mod._auth_store_lock, auth_nous._nous_shared_store_lock
        from contextlib import contextmanager

        @contextmanager
        def profile(*a, **k):
            order.append("profile")
            with real_profile(*a, **k):
                yield

        @contextmanager
        def shared(*a, **k):
            order.append("shared")
            with real_shared(*a, **k):
                yield
        monkeypatch.setattr(auth_mod, "_auth_store_lock", profile)
        monkeypatch.setattr(auth_nous, "_nous_shared_store_lock", shared)
        anon_auth.ensure_portal_identity(explicit=True)
        assert order[:2] == ["profile", "shared"]


class TestConnectorTokenPath:
    def test_opt_out_hides_the_free_tier_from_connectors_including_cached_tokens(self, portal, monkeypatch):
        anon_auth.ensure_portal_identity(explicit=True)
        from tools import managed_tool_gateway as mtg
        assert mtg.read_nous_access_token()  # now a cached, valid JWT exists
        _write_config(monkeypatch, guest=False)
        assert mtg.peek_nous_access_token() is None
        assert mtg.read_nous_access_token() is None

    def test_connector_path_replaces_a_dead_credential_once(self, portal):
        first = anon_auth.ensure_portal_identity(explicit=True)
        from hermes_cli.auth import _auth_store_lock, _save_auth_store
        with _auth_store_lock():
            store = _load_auth_store()
            store["providers"]["nous"]["expires_at"] = "2000-01-01T00:00:00+00:00"
            store["providers"]["nous"]["access_token"] = _jwt(exp=1)
            _save_auth_store(store)
        portal.dead_tokens.add(first["anon_token"])
        from tools import managed_tool_gateway as mtg
        token = mtg.read_nous_access_token()
        assert token and token != _jwt(exp=1)
        assert _load_auth_store()["providers"]["nous"]["anon_token"] != first["anon_token"]
        assert portal.minted == 2
