"""Regression tests for #100339 / #121649: a cloned profile must never keep a copy of
the root's single-use Nous OAuth grant, and a profile whose auth.json IS the root store
(symlink / hardlink) is not a clone.

Real imports, real temp HERMES_HOME root + named profile, real auth.json I/O.
"""
from __future__ import annotations

import json
import os
import time

import pytest


@pytest.fixture
def fleet(tmp_path, monkeypatch):
    """Root HERMES_HOME with an empty auth store."""
    root = tmp_path / "hermes-root"
    root.mkdir()
    (tmp_path / "fakehome").mkdir()
    monkeypatch.setenv("HOME", str(tmp_path / "fakehome"))
    monkeypatch.setenv("HERMES_HOME", str(root))
    import hermes_constants
    hermes_constants._default_hermes_root_memo = None  # type: ignore[attr-defined]
    (root / "auth.json").write_text(json.dumps({"version": 1, "providers": {}}))

    def use(home):
        """Switch the process to *home* (root or a profile dir)."""
        monkeypatch.setenv("HERMES_HOME", str(home))
        hermes_constants._default_hermes_root_memo = None  # type: ignore[attr-defined]
        import hermes_cli.auth as auth_mod
        auth_mod._global_auth_store_cache = None

    return {"root": root, "use": use}


def _profile(fleet, name, **kw):
    from hermes_cli.profiles import create_profile
    fleet["use"](fleet["root"])
    return create_profile(name, **kw)


def test_strip_helper_drops_cloned_nous_refresh_grant(tmp_path, fleet):
    """Nous refresh tokens rotate on use: a cloned providers block is a fork (#121649)."""
    from hermes_cli.auth import strip_cloned_single_use_oauth_grants
    grant = {"access_token": "AT1", "refresh_token": "RT1", "agent_key": "AK"}
    root_store = json.loads((fleet["root"] / "auth.json").read_text())
    root_store["providers"]["nous"] = dict(grant)
    (fleet["root"] / "auth.json").write_text(json.dumps(root_store))
    pdir = _profile(fleet, "nousstrip")
    (pdir / "auth.json").write_text(json.dumps({"version": 1, "providers": {"nous": dict(grant)}}))
    summary = strip_cloned_single_use_oauth_grants(pdir)
    store = json.loads((pdir / "auth.json").read_text())
    assert summary["providers"] == ["nous"]
    assert "nous" not in store["providers"]


def test_strip_helper_is_a_noop_without_credentials(tmp_path):
    from hermes_cli.auth import strip_cloned_single_use_oauth_grants
    assert strip_cloned_single_use_oauth_grants(tmp_path) == {"providers": []}


@pytest.mark.parametrize(
    "link",
    [
        lambda target, alias: alias.symlink_to(target),
        lambda target, alias: os.link(target, alias),
    ],
    ids=["symlink", "hardlink"],
)
def test_strip_helper_leaves_shared_root_auth_store_unchanged(fleet, link):
    """A shared auth store is one grant, not a cloned credential copy."""
    from hermes_cli.auth import strip_cloned_single_use_oauth_grants

    root = fleet["root"]
    _seed_nous_grant(root)
    before = (root / "auth.json").read_text()
    shared = _shared_profile(fleet, "shared", link=link)

    assert strip_cloned_single_use_oauth_grants(shared) == {"providers": []}
    assert (root / "auth.json").read_text() == before


def test_strip_helper_fails_closed_when_root_store_cannot_be_resolved(fleet, monkeypatch):
    """Credential hygiene must not mutate auth when store identity is unknown."""
    from hermes_cli.auth import strip_cloned_single_use_oauth_grants
    import hermes_constants

    root = fleet["root"]
    _seed_nous_grant(root)
    before = (root / "auth.json").read_text()
    shared = _shared_profile(
        fleet, "shared", link=lambda target, alias: alias.symlink_to(target))
    monkeypatch.setattr(
        hermes_constants, "get_default_hermes_root",
        lambda: (_ for _ in ()).throw(OSError("root unavailable")))

    assert strip_cloned_single_use_oauth_grants(shared) == {"providers": []}
    assert (root / "auth.json").read_text() == before


def test_strip_helper_fails_closed_when_store_identity_check_errors(fleet, monkeypatch):
    """A transient stat failure must not be interpreted as two stores."""
    from hermes_cli.auth import strip_cloned_single_use_oauth_grants

    root = fleet["root"]
    _seed_nous_grant(root)
    copied = _profile(fleet, "copied")
    (copied / "auth.json").write_text((root / "auth.json").read_text())
    before = (copied / "auth.json").read_text()
    monkeypatch.setattr(
        type(copied), "samefile",
        lambda *args, **kwargs: (_ for _ in ()).throw(OSError("stat unavailable")))

    assert strip_cloned_single_use_oauth_grants(copied) == {"providers": []}
    assert (copied / "auth.json").read_text() == before


def _seed_nous_grant(root):
    """Give the root store a nous providers block."""
    fresh = int((time.time() + 3600) * 1000)
    store = json.loads((root / "auth.json").read_text())
    store["providers"]["nous"] = {
        "access_token": "nous-AT0", "refresh_token": "nous-RT0", "expires_at_ms": fresh,
        "last_refresh": fresh / 1000.0,
    }
    (root / "auth.json").write_text(json.dumps(store))


def _link_same_file(target, alias):
    """Make ``alias`` the SAME store as ``target``: a symlink where the host
    permits one, a hardlink where it does not (Windows without SeCreateSymbolicLink
    privilege raises WinError 1314). Both flavors are one file — the contract
    (``_is_same_auth_store``) is ``samefile``/resolved-path equality, not the link
    flavor, so the test exercises the same contract on either host."""
    try:
        alias.symlink_to(target)
    except (OSError, NotImplementedError):
        if alias.is_symlink() or alias.exists():
            alias.unlink()
        os.link(target, alias)


def _shared_profile(fleet, name, *, link=_link_same_file):
    """Profile whose auth.json IS the root store (``link`` makes the alias)."""
    pdir = _profile(fleet, name)
    pdir.mkdir(parents=True, exist_ok=True)
    alias = pdir / "auth.json"
    if alias.is_symlink() or alias.exists():
        alias.unlink()
    link(fleet["root"] / "auth.json", alias)
    return pdir
