"""Tests for hermes_cli.web_server and related config utilities."""

import os
import re
import shutil
import sys
from pathlib import Path
from unittest.mock import patch, MagicMock

import pytest

from hermes_cli.config import (
    reload_env,
    redact_key,
    OPTIONAL_ENV_VARS,
)
import hermes_cli.config as _cfg_mod
import hermes_cli.web_server_config as _web_server_config
import hermes_cli.web_server_sessions as _web_server_sessions


# ---------------------------------------------------------------------------
# reload_env tests
# ---------------------------------------------------------------------------


class TestReloadEnv:
    """Tests for reload_env() — re-reads .env into os.environ."""

    def test_adds_new_vars(self, tmp_path):
        """reload_env() adds vars from .env that are not in os.environ."""
        env_file = tmp_path / ".env"
        env_file.write_text("TEST_RELOAD_VAR=hello123\n", encoding="utf-8")
        with patch.dict(reload_env.__globals__, {"get_env_path": lambda: env_file}):
            os.environ.pop("TEST_RELOAD_VAR", None)
            count = reload_env()
            assert count >= 1
            assert os.environ.get("TEST_RELOAD_VAR") == "hello123"
        os.environ.pop("TEST_RELOAD_VAR", None)


    def test_removes_deleted_known_vars(self, tmp_path):
        """reload_env() removes known Hermes vars not present in .env."""
        env_file = tmp_path / ".env"
        env_file.write_text("")  # empty .env
        # Pick a known key from OPTIONAL_ENV_VARS
        known_key = next(iter(OPTIONAL_ENV_VARS.keys()))
        with patch.dict(reload_env.__globals__, {"get_env_path": lambda: env_file}):
            os.environ[known_key] = "stale_value"
            count = reload_env()
            assert known_key not in os.environ
            assert count >= 1


# ---------------------------------------------------------------------------
# redact_key tests
# ---------------------------------------------------------------------------


class TestRedactKey:
    def test_long_key_shows_prefix_suffix(self):
        result = redact_key("sk-1234567890abcdef")
        assert result.startswith("sk-1")
        assert result.endswith("cdef")
        assert "..." in result

    def test_short_key_fully_masked(self):
        assert redact_key("short") == "***"




    def test_session_token_resolution_preserves_loaded_app_auth(self, monkeypatch):
        import hermes_cli.web_server as ws
        import hermes_cli.web_server_session_token as st
        from starlette.testclient import TestClient

        original_app = ws.app
        original_header_name = ws._SESSION_HEADER_NAME
        original_token = ws._SESSION_TOKEN
        monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "desktop-seeded-token")
        assert st.resolve_session_token() == "desktop-seeded-token"
        monkeypatch.delenv("HERMES_DASHBOARD_SESSION_TOKEN", raising=False)
        with patch.object(st.secrets, "token_urlsafe", return_value="generated-token"):
            assert st.resolve_session_token() == "generated-token"

        client = TestClient(original_app)
        client.headers[original_header_name] = original_token
        assert client.get("/api/__session_token_probe").status_code == 404
        assert ws.app is original_app
        assert ws._SESSION_HEADER_NAME == original_header_name
        assert ws._SESSION_TOKEN == original_token



# ---------------------------------------------------------------------------
# web_server tests (FastAPI endpoints)
# ---------------------------------------------------------------------------

class TestWebServerEndpoints:
    """Test the FastAPI REST endpoints using Starlette TestClient."""

    @pytest.fixture(autouse=True)
    def _setup_test_client(self, monkeypatch, _isolate_hermes_home):
        """Create a TestClient and isolate the state DB under the test HERMES_HOME."""
        try:
            from starlette.testclient import TestClient
        except ImportError:
            pytest.skip("fastapi/starlette not installed")

        import hermes_state
        from hermes_constants import get_hermes_home
        from hermes_cli.web_server import app, _SESSION_HEADER_NAME, _SESSION_TOKEN

        monkeypatch.setattr(hermes_state, "DEFAULT_DB_PATH", get_hermes_home() / "state.db")

        self.client = TestClient(app)
        self.client.headers[_SESSION_HEADER_NAME] = _SESSION_TOKEN

    def test_failed_schema_probes_never_escalate_reads(self, monkeypatch):
        from fastapi import HTTPException
        from hermes_constants import get_hermes_home
        from hermes_state import SessionDB

        db_path = get_hermes_home() / "state.db"
        seed = SessionDB(db_path=db_path)
        seed.create_session("unfixable", source="cli")
        seed.close()
        monkeypatch.setattr(
            _web_server_sessions, "_session_db_read_probe_statements",
            lambda: ('SELECT "sessions"."not_a_real_column" FROM "sessions" LIMIT 0',))
        before = db_path.read_bytes()
        for _ in range(2):
            with pytest.raises(HTTPException, match="schema") as caught:
                _web_server_sessions._open_session_db_for_profile(None, read_only=True)
            assert caught.value.status_code == 503
            assert db_path.read_bytes() == before

    def test_generic_corruption_does_not_trigger_writable_heal(
        self, tmp_path, monkeypatch
    ):
        """Unscoped SQLITE_CORRUPT must not escalate a dashboard read to writes."""
        import sqlite3

        import hermes_state

        db_path = tmp_path / "state.db"
        db_path.write_bytes(b"not-empty")
        opens = []

        def corrupt_open(*_args, **kwargs):
            opens.append(kwargs.get("read_only", False))
            raise sqlite3.DatabaseError("database disk image is malformed")

        monkeypatch.setattr(hermes_state, "SessionDB", corrupt_open)

        from fastapi import HTTPException
        with pytest.raises(HTTPException, match="corrupt"):
            _web_server_sessions._open_session_db_at_path(db_path, read_only=True)

        assert opens == [True]

    def test_decode_error_never_triggers_writable_heal(self, tmp_path, monkeypatch):
        import hermes_state
        from fastapi import HTTPException

        db_path = tmp_path / "state.db"
        db_path.write_bytes(b"not-empty")
        opens = []

        def corrupt_open(*_args, **kwargs):
            opens.append(kwargs.get("read_only", False))
            raise UnicodeDecodeError("utf-8", b"\x81", 0, 1, "invalid start byte")

        monkeypatch.setattr(hermes_state, "SessionDB", corrupt_open)
        with pytest.raises(HTTPException, match="corrupt"):
            _web_server_sessions._open_session_db_at_path(db_path, read_only=True)
        assert opens == [True]

    def test_pick_silent_default_model_empty_list_returns_empty_string(self):
        """Empty model list must return \"\" so the caller degrades gracefully."""
        from hermes_cli.models import pick_silent_default_model

        assert pick_silent_default_model([], "nous") == ""
        assert pick_silent_default_model([], "") == ""
        assert pick_silent_default_model([], "openrouter") == ""

    def test_is_anthropic_frontier_tier(self):
        """Unit coverage for the frontier-tier predicate used by the cost-safe
        silent policy. Anchored on the claude- prefix so community/distill
        slugs whose lowercase form merely contains opus are rejected."""
        from hermes_cli.models import _is_anthropic_frontier_tier

        # Opus + Fable, dash + dot, vendor-prefixed, colon-suffixed.
        assert _is_anthropic_frontier_tier("claude-opus-4-8") is True
        assert _is_anthropic_frontier_tier("claude-opus-4.8") is True
        assert _is_anthropic_frontier_tier("anthropic/claude-opus-4.8") is True
        assert _is_anthropic_frontier_tier("claude-fable-5") is True
        assert _is_anthropic_frontier_tier("anthropic/claude-fable-5") is True
        assert _is_anthropic_frontier_tier("anthropic/claude-fable-5:thinking") is True
        assert _is_anthropic_frontier_tier("claude-opus-5-0") is True  # forward-compat

        # Sonnet / Haiku remain non-frontier.
        assert _is_anthropic_frontier_tier("claude-sonnet-5") is False
        assert _is_anthropic_frontier_tier("claude-haiku-4.5") is False
        assert _is_anthropic_frontier_tier("anthropic/claude-sonnet-4.6") is False

        # Community / distill / non-Anthropic must not match.
        assert _is_anthropic_frontier_tier("qwopus3.6-27b-coder") is False
        assert _is_anthropic_frontier_tier("jackrong/qwopus3.6-27b-coder") is False
        assert _is_anthropic_frontier_tier("openai/gpt-5.5") is False
        assert _is_anthropic_frontier_tier("z-ai/glm-5.2") is False
        assert _is_anthropic_frontier_tier("") is False
        assert _is_anthropic_frontier_tier(None) is False


# ---------------------------------------------------------------------------
# _build_schema_from_config tests
# ---------------------------------------------------------------------------


class TestBuildSchemaFromConfig:


    def test_timezone_field_is_searchable_select(self):
        """timezone must ship as a searchable, clearable select of IANA ids.

        Desktop renders this via SearchableSelect (Popover + cmdk); the old
        free-text input let users type invalid timezone strings (#68970).
        Invariants, not snapshots: valid IANA entries present, sorted, no
        blank entry server-side (the clear item is client-side via
        ``clearable``), and never empty even without tzdata (UTC fallback).
        """
        from hermes_cli.web_server_config import CONFIG_SCHEMA, _timezone_options

        entry = CONFIG_SCHEMA["timezone"]
        assert entry["type"] == "select"
        assert entry.get("searchable") is True
        assert entry.get("clearable") is True
        options = entry["options"]
        assert len(options) >= 1
        assert options == sorted(options)
        assert "" not in options
        assert "UTC" in options
        # Fallback path: never returns an empty list.
        assert len(_timezone_options()) >= 1

    def test_dynamic_merge_recomputes_memory_provider_options(self, monkeypatch):
        """The per-request schema merge re-discovers memory providers.

        The import-time _SCHEMA_OVERRIDES freezes the list at server start;
        _schema_with_dynamic_provider_options must recompute it so a provider
        installed mid-session is selectable without a restart.
        """

        monkeypatch.setattr(_cfg_mod, "load_config", lambda: {"memory": {"provider": "honcho"}})
        monkeypatch.setattr(
            _web_server_config,
            "_memory_provider_options",
            lambda: ["", "honcho", "mem0", "freshly_installed"],
        )

        fields = _web_server_config._schema_with_dynamic_provider_options()

        assert "freshly_installed" in fields["memory.provider"]["options"]
        # The entry is copied, not mutated in place, and keeps its select type.
        assert fields["memory.provider"]["type"] == "select"
        assert _web_server_config.CONFIG_SCHEMA["memory.provider"] is not fields["memory.provider"]


# ---------------------------------------------------------------------------
# Desktop-owned loopback backends are not gated by dashboard.public_url (#96490)
# ---------------------------------------------------------------------------


class TestDesktopLoopbackAuthExemption:
    """``_desktop_loopback_auth_exempt`` decides the #96490 exemption."""

    def test_exempt_with_desktop_env_and_session_token_on_loopback(self, monkeypatch):
        from hermes_cli import web_server

        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "desktop-minted")
        assert web_server._desktop_loopback_auth_exempt("127.0.0.1") is True
        assert web_server._desktop_loopback_auth_exempt("::1") is True

    def test_exempt_via_ssh_spawn_credentials_without_env_token(self, monkeypatch):
        from hermes_cli import web_server

        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.delenv("HERMES_DASHBOARD_SESSION_TOKEN", raising=False)
        assert web_server._desktop_loopback_auth_exempt(
            "127.0.0.1", ssh_session_token="tok"
        )
        assert web_server._desktop_loopback_auth_exempt(
            "127.0.0.1", ssh_owner_nonce="nonce"
        )

    def test_not_exempt_without_desktop_env(self, monkeypatch):
        from hermes_cli import web_server

        monkeypatch.delenv("HERMES_DESKTOP", raising=False)
        monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "tok")
        assert web_server._desktop_loopback_auth_exempt("127.0.0.1") is False

    def test_not_exempt_without_any_credential(self, monkeypatch):
        from hermes_cli import web_server

        # HERMES_DESKTOP=1 alone is not enough: a plain serve with the env var
        # exported must stay gated.
        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.delenv("HERMES_DASHBOARD_SESSION_TOKEN", raising=False)
        assert web_server._desktop_loopback_auth_exempt("127.0.0.1") is False

    def test_not_exempt_on_non_loopback_bind(self, monkeypatch):
        from hermes_cli import web_server

        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "tok")
        assert web_server._desktop_loopback_auth_exempt("0.0.0.0") is False
        assert web_server._desktop_loopback_auth_exempt("192.168.1.10") is False

    def test_public_url_engages_gate_for_non_desktop_loopback(self, monkeypatch):
        from hermes_cli import web_server

        # Sanity: the base behaviour is untouched — a non-Desktop loopback
        # serve with a public_url configured stays ticket-gated.
        monkeypatch.delenv("HERMES_DESKTOP", raising=False)
        assert web_server.should_require_dashboard_auth(
            "127.0.0.1", frozenset({"dash.example.com"})
        ) is True


class TestDesktopHostRendezvousIsolation:
    """Desktop pool children have a private lifecycle, not a host ownership role."""

    def test_desktop_backend_does_not_claim_the_host_serve_record(self, monkeypatch, tmp_path):
        """A Desktop child must not block a separately supervised public dashboard, yet a
        terminal `hermes plugins install` on a Desktop-only box must still find it (#119644):
        it publishes under its OWN role, which the attach ladder never reads."""
        import io
        import urllib.request
        from gateway import host_rendezvous as hr
        from hermes_cli import web_server
        from hermes_cli.main_dashboard import _host_backend_attachment
        from hermes_cli.plugins_activation import notify_serve_backend

        monkeypatch.setenv("HERMES_GATEWAY_LOCK_DIR", str(tmp_path / "locks"))
        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "desktop-spawn-token")
        monkeypatch.setattr(web_server, "_SESSION_TOKEN", "desktop-spawn-token")
        monkeypatch.setattr(hr, "cleanup_on_exit", lambda role: None)
        dialed = []

        class _Reply(io.BytesIO):
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

        def _fake_urlopen(request, timeout=None):
            dialed.append((request.full_url, request.get_header("X-hermes-session-token")))
            return _Reply(b'{"ok": true}')

        monkeypatch.setattr(urllib.request, "urlopen", _fake_urlopen)
        try:
            web_server._publish_host_rendezvous("127.0.0.1", 9231)

            # Not a host owner: the supervised public dashboard's attach ladder sees nobody.
            assert hr.read_record(hr.ROLE_SERVE) is None
            assert _host_backend_attachment() is None
            # ...but a terminal `hermes plugins install` still lights up its open chats.
            assert notify_serve_backend("demo", tmp_path) == {"ok": True}
            assert dialed == [("http://127.0.0.1:9231/api/dashboard/agent-plugins/activate",
                               "desktop-spawn-token")]
        finally:
            hr.clear_record(hr.ROLE_DESKTOP_SERVE)
            hr.release_host_lock(hr.ROLE_DESKTOP_SERVE)

    def test_standalone_backend_still_claims_the_host_serve_record(self, monkeypatch):
        """The Desktop exclusion must not alter standalone dashboard discovery — including a
        supervised service whose shell merely inherited HERMES_DESKTOP=1 without the token."""
        from gateway import host_rendezvous as hr
        from hermes_cli import web_server

        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.delenv("HERMES_DASHBOARD_SESSION_TOKEN", raising=False)
        claimed = []
        published = []
        monkeypatch.setattr(
            hr,
            "claim_host_lock",
            lambda role: (claimed.append(role) or (hr.HostLockOutcome.ACQUIRED, None)),
        )
        monkeypatch.setattr(hr, "publish_record", lambda *args, **kwargs: published.append((args, kwargs)))
        monkeypatch.setattr(hr, "cleanup_on_exit", lambda role: None)

        web_server._publish_host_rendezvous("0.0.0.0", 9119)

        assert claimed == [hr.ROLE_SERVE]
        assert published[0][0] == (hr.ROLE_SERVE,)
        assert published[0][1]["host"] == "0.0.0.0"
        assert published[0][1]["port"] == 9119


class TestOrphanedOwnerReclaim:
    """HELD_BY_OTHER against a dead session's orphan must re-claim, not loop observe-only (#121964).

    The conflicting owner is alive (re-parented to init), so ``record_is_stale()`` never fires
    and the old code returned observe-only forever: every attach retried against the same orphan.
    """

    def _owner_record(self, pid=555, create_time=55.0):
        from gateway import host_rendezvous as hr

        return hr.HostRecord(
            role=hr.ROLE_SERVE, pid=pid, create_time=create_time, host="0.0.0.0", port=9119,
            protocol_version=hr.HOST_PROTOCOL_VERSION, token_fingerprint="", profiles=("default",),
            updated_at="2026-09-24T00:00:00+00:00")

    def _owner_entry(self, pid=555, create_time=55.0, spawner_pid=700, spawner_create=7.0):
        from hermes_cli import process_identity as pi
        from pathlib import Path as _Path

        return {
            "pid": pid, "create_time": create_time, "purpose": "serve",
            "install": pi.install_id(_Path("/x/install")),
            "spawner_pid": spawner_pid, "spawner_create": spawner_create,
            "registered_at": 0.0, "argv": "",
        }

    def _run_publish(self, monkeypatch, tmp_path, *, entry, procs):
        """Drive ``_publish_host_rendezvous`` through HELD_BY_OTHER with a faked owner world.

        First claim fails (the orphan holds the flock), the retry succeeds (it died); returns
        ``(claimed, published, fake_procs)``.
        """
        import types
        from gateway import host_rendezvous as hr
        from hermes_cli import web_server
        from hermes_cli import process_identity as pi

        monkeypatch.setenv("HERMES_GATEWAY_LOCK_DIR", str(tmp_path / "locks"))
        monkeypatch.setattr(web_server, "is_desktop_owned_backend", lambda: False)
        claims = iter([hr.HostLockOutcome.HELD_BY_OTHER, hr.HostLockOutcome.ACQUIRED])
        claimed, published = [], []
        monkeypatch.setattr(
            hr, "claim_host_lock",
            lambda role: (claimed.append(role) or (next(claims), None)),
        )
        monkeypatch.setattr(hr, "read_record", lambda role, **kw: self._owner_record())
        monkeypatch.setattr(hr, "publish_record", lambda *a, **k: published.append((a, k)))
        monkeypatch.setattr(hr, "cleanup_on_exit", lambda role: None)
        monkeypatch.setattr(pi, "ledger_entries", lambda **kw: [entry])

        made = {}

        def _process(pid):
            if pid not in procs:
                raise fake_psutil.NoSuchProcess(pid)
            if pid not in made:
                proc = MagicMock()
                proc.pid = pid
                proc.create_time.return_value = procs[pid]
                made[pid] = proc
            return made[pid]

        fake_psutil = types.SimpleNamespace(
            Process=_process,
            NoSuchProcess=type("NoSuchProcess", (Exception,), {}),
            TimeoutExpired=type("TimeoutExpired", (Exception,), {}),
            STATUS_ZOMBIE="zombie",
        )
        monkeypatch.setitem(sys.modules, "psutil", fake_psutil)

        web_server._publish_host_rendezvous("0.0.0.0", 9119)
        return claimed, published, made

    def test_dead_spawner_owner_is_reaped_and_lock_reclaimed(self, monkeypatch, tmp_path):
        """Spawner provably gone: the orphan is terminated and this backend publishes."""
        entry = self._owner_entry(spawner_pid=700, spawner_create=7.0)  # 700 not alive
        claimed, published, made = self._run_publish(
            monkeypatch, tmp_path, entry=entry, procs={555: 55.0})

        assert made[555].terminate.called
        assert claimed == ["serve", "serve"]  # conflict, then re-claim after the reap
        assert published and published[0][0][0] == "serve"

    def test_live_spawner_owner_stays_observe_only(self, monkeypatch, tmp_path):
        """Spawner alive: never touch, never re-claim — the old observe-only stands."""
        entry = self._owner_entry(spawner_pid=500, spawner_create=5.0)
        claimed, published, made = self._run_publish(
            monkeypatch, tmp_path, entry=entry, procs={555: 55.0, 500: 5.0})

        assert 555 not in made  # no signal attempted
        assert claimed == ["serve"]  # no retry: nothing was reaped
        assert published == []

    def test_unprovable_owner_is_untouched(self, monkeypatch, tmp_path):
        """Null spawner whose parent is alive: unprovable means never touch."""
        from hermes_cli import dashboard_procs

        entry = self._owner_entry(spawner_pid=None, spawner_create=None)
        monkeypatch.setattr(dashboard_procs, "_process_ppid", lambda pid: 1234)
        claimed, published, made = self._run_publish(
            monkeypatch, tmp_path, entry=entry, procs={555: 55.0})

        assert 555 not in made
        assert claimed == ["serve"]
        assert published == []


# ---------------------------------------------------------------------------
# Model context length: normalize/denormalize + /api/model/info
# ---------------------------------------------------------------------------


class TestModelContextLength:
    """Tests for model_context_length in normalize/denormalize and /api/model/info."""

    def test_normalize_extracts_context_length_from_dict(self):
        """normalize should surface context_length from model dict."""
        from hermes_cli.web_server_config import _normalize_config_for_web

        cfg = {
            "model": {
                "default": "anthropic/claude-opus-4.6",
                "provider": "openrouter",
                "context_length": 200000,
            }
        }
        result = _normalize_config_for_web(cfg)
        assert result["model"] == "anthropic/claude-opus-4.6"
        assert result["model_context_length"] == 200000

    def test_normalize_bare_string_model_yields_zero(self):
        """normalize should set model_context_length=0 for bare string model."""
        from hermes_cli.web_server_config import _normalize_config_for_web

        result = _normalize_config_for_web({"model": "anthropic/claude-sonnet-4"})
        assert result["model"] == "anthropic/claude-sonnet-4"
        assert result["model_context_length"] == 0


    def test_denormalize_writes_context_length_into_model_dict(self):
        """denormalize should write model_context_length back into model dict."""
        from hermes_cli.web_server_config import _denormalize_config_from_web
        from hermes_cli.config import save_config

        # Set up disk config with model as a dict
        save_config({
            "model": {"default": "anthropic/claude-opus-4.6", "provider": "openrouter"}
        })

        result = _denormalize_config_from_web({
            "model": "anthropic/claude-opus-4.6",
            "model_context_length": 100000,
        })
        assert isinstance(result["model"], dict)
        assert result["model"]["context_length"] == 100000
        assert "model_context_length" not in result  # virtual field removed

    def test_denormalize_context_length_alone_is_applied(self):
        """The Settings autosave now sends a diff, not the full draft: editing
        only the Context Window control must not omit ``model`` and thereby
        drop the context_length edit on the floor (#89597 review)."""
        from hermes_cli.web_server_config import _denormalize_config_from_web
        from hermes_cli.config import save_config

        save_config({
            "model": {"default": "anthropic/claude-sonnet-4", "provider": "anthropic",
                      "context_length": 100000}
        })

        result = _denormalize_config_from_web({"model_context_length": 200000})
        assert isinstance(result["model"], dict)
        assert result["model"]["context_length"] == 200000
        assert result["model"]["default"] == "anthropic/claude-sonnet-4"

    def test_denormalize_model_alone_preserves_context_length(self):
        """The mirror case: editing only the Model field must not silently
        wipe an existing context_length override just because the diff omits
        the unrelated model_context_length key (#89597 review).

        No ``provider`` on disk here on purpose: that keeps this test isolated
        to the diff-omission bug rather than the separate, pre-existing (and
        intentional, see ``_apply_main_model_assignment``) behavior where a
        real provider switch drops the context_length override."""
        from hermes_cli.web_server_config import _denormalize_config_from_web
        from hermes_cli.config import save_config

        save_config({
            "model": {"default": "anthropic/claude-sonnet-4", "context_length": 150000}
        })

        result = _denormalize_config_from_web({"model": "anthropic/claude-opus-4.6"})
        assert result["model"]["context_length"] == 150000
        assert result["model"]["default"] == "anthropic/claude-opus-4.6"


class TestStatusInstallId:
    """Stable per-install identity on /api/status.

    Behaviour contracts: the id is minted once, persisted under the ROOT
    Hermes home (not the profile home), survives a fresh process-cache read,
    and is byte-identical for every profile served by the same install — the
    desktop uses it to collapse duplicate roster rows when one backend is
    registered under two addresses.
    """

    @pytest.fixture(autouse=True)
    def _setup_test_client(self, monkeypatch):
        import hermes_cli.install_identity as ws

        # Fresh process cache per test: the cache is process-global by design
        # (stability), so tests must not observe a previous test's id.
        monkeypatch.setattr(ws, "_INSTALL_ID_CACHE", {"value": None})

    def test_install_id_survives_process_cache_reset(self, monkeypatch):
        """A restart (fresh cache) re-reads the SAME persisted id."""
        import hermes_cli.install_identity as ws

        first = ws.get_install_id()
        assert first
        monkeypatch.setattr(ws, "_INSTALL_ID_CACHE", {"value": None})
        assert ws.get_install_id() == first

    def test_all_profiles_of_one_install_share_the_id(self, monkeypatch, tmp_path):
        """HERMES_HOME=<root> and HERMES_HOME=<root>/profiles/<name> resolve to
        the same id file — profiles share one physical install identity."""
        import hermes_cli.install_identity as ws

        root = tmp_path / "hermes-root"
        profile_home = root / "profiles" / "research"
        profile_home.mkdir(parents=True)

        monkeypatch.setenv("HERMES_HOME", str(root))
        monkeypatch.setattr(ws, "_INSTALL_ID_CACHE", {"value": None})
        root_id = ws.get_install_id()
        assert root_id

        monkeypatch.setenv("HERMES_HOME", str(profile_home))
        monkeypatch.setattr(ws, "_INSTALL_ID_CACHE", {"value": None})
        assert ws.get_install_id() == root_id
        # Exactly one id file exists — under the root, not the profile home.
        assert (root / "install_id").is_file()
        assert not (profile_home / "install_id").exists()

    def test_corrupt_id_file_is_replaced_not_propagated(self, monkeypatch, tmp_path):
        import hermes_cli.install_identity as ws

        root = tmp_path / "hermes-root"
        root.mkdir()
        (root / "install_id").write_text("not-a-valid-id\n", encoding="utf-8")
        monkeypatch.setenv("HERMES_HOME", str(root))
        monkeypatch.setattr(ws, "_INSTALL_ID_CACHE", {"value": None})

        value = ws.get_install_id()
        assert value and re.fullmatch(r"[0-9a-f]{32}", value)
        assert (root / "install_id").read_text(encoding="utf-8").strip() == value


# ---------------------------------------------------------------------------
# /api/pty WebSocket — terminal bridge for the dashboard "Chat" tab.
#
# These tests drive the endpoint with a tiny fake command (typically ``cat``
# or ``sh -c 'printf …'``) instead of the real ``hermes --tui`` binary.  The
# endpoint resolves its argv through ``_resolve_chat_argv``, so tests
# monkeypatch that hook.
# ---------------------------------------------------------------------------

class TestPluginAPIAuth:
    """Tests that plugin API routes require the session token (issue #19533)."""

    @pytest.fixture(autouse=True)
    def _setup_test_client(self, monkeypatch, _isolate_hermes_home):
        """Create a TestClient without the session token header."""
        try:
            from starlette.testclient import TestClient
        except ImportError:
            pytest.skip("fastapi/starlette not installed")

        import hermes_state
        from hermes_constants import get_hermes_home
        from hermes_cli.web_server import app, _SESSION_HEADER_NAME, _SESSION_TOKEN

        monkeypatch.setattr(hermes_state, "DEFAULT_DB_PATH", get_hermes_home() / "state.db")

        self.client = TestClient(app)
        self.auth_client = TestClient(app)
        self.auth_client.headers[_SESSION_HEADER_NAME] = _SESSION_TOKEN



    def test_plugin_patch_requires_auth(self):
        """Plugin PATCH routes should return 401 without a valid session token.

        PATCH is the mutation method most commonly used by the dashboard for
        kanban task edits — explicitly cover it so a future middleware
        regression that whitelists non-GET methods can't sneak through.
        """
        resp = self.client.patch(
            "/api/plugins/kanban/tasks/t_fake",
            json={"title": "renamed"},
        )
        assert resp.status_code == 401


    def test_non_kanban_plugin_route_requires_auth(self):
        """Auth must be plugin-agnostic, not kanban-specific.

        The middleware fix is at the gate level (no per-plugin allowlist),
        so any plugin's API surface — kanban, hermes-achievements, future
        plugins — must require the session token. Hit a non-kanban plugin
        path to lock that in.
        """
        # Real plugin path (hermes-achievements is loaded by default).
        resp = self.client.get("/api/plugins/hermes-achievements/overview")
        assert resp.status_code == 401
        # Same for an arbitrary plugin namespace that doesn't even exist —
        # the middleware should 401 before routing decides 404, so an
        # attacker can't fingerprint plugin names by status codes.
        resp = self.client.get("/api/plugins/_definitely_not_a_plugin_/anything")
        assert resp.status_code == 401


from hermes_cli import main_tui_launch


skip_on_windows = pytest.mark.skipif(
    sys.platform.startswith("win"), reason="PTY bridge is POSIX-only"
)


@skip_on_windows
class TestPtyWebSocket:

    def test_tui_python_command_uses_child_path(self, tmp_path):
        """Bare Python commands are resolved from the TUI child's PATH."""

        command = f"hermes-review-python{Path(sys.executable).suffix}"
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        executable = bin_dir / command
        # copy2, not os.link: tmp_path may sit on a different filesystem than
        # the venv (tmpfs /tmp vs disk home) where hard links raise EXDEV.
        shutil.copy2(sys.executable, executable)
        env = {
            "HERMES_CWD": str(tmp_path),
            "HERMES_PYTHON": command,
            "PATH": str(bin_dir),
        }

        main_tui_launch._apply_tui_python_env(env)

        assert env["HERMES_PYTHON"] == command


class TestSubmittedCustomEndpointSurvivesAssignment:
    """#115661 follow-up: a bare-``custom`` main-slot pick carries the submitted endpoint as the
    current one (see ``_validated_main_model_selection``). Once the switch's credential step
    re-resolves that target, an env endpoint (``CUSTOM_BASE_URL`` / ``OPENROUTER_BASE_URL``) could
    replace what the user typed and had persisted."""

    def test_submitted_custom_endpoint_wins_over_an_env_endpoint(self, monkeypatch):
        from hermes_cli.web_server_config import _apply_main_model_assignment, _validated_main_model_selection

        monkeypatch.setenv("CUSTOM_BASE_URL", "http://127.0.0.1:9999/v1")
        monkeypatch.setattr(
            "hermes_cli.models_validate.validate_requested_model",
            lambda *a, **k: {"accepted": True, "persist": True, "recognized": True, "message": None})
        monkeypatch.setattr("hermes_cli.model_switch.get_model_info", lambda *a, **k: None)
        monkeypatch.setattr("hermes_cli.model_switch.get_model_capabilities", lambda *a, **k: None)

        cfg = {"model": {"provider": "openrouter", "default": "m"}}
        result = _validated_main_model_selection(
            cfg, "custom", "qwen3:8b", "https://api.anthropic.com", "submitted-key")

        assert result.base_url == "https://api.anthropic.com"
        # The wire protocol follows the endpoint that gets persisted, not the displaced env host.
        assert result.api_mode == "anthropic_messages"
        applied = _apply_main_model_assignment(cfg.get("model", {}), result, "submitted-key")
        assert applied["base_url"] == "https://api.anthropic.com"
        assert applied["api_mode"] == "anthropic_messages"
        assert applied["api_key"] == "submitted-key"
