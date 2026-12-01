"""Tests for the desktop app build: packaged entry, macOS signing, stage-and-swap."""

from __future__ import annotations

import os
import subprocess
import sys
import types
from pathlib import Path
from unittest.mock import patch

import pytest

from hermes_cli import main as cli_main
from hermes_cli import main_desktop


@pytest.fixture(autouse=True)
def _prepared_build_environment(monkeypatch):
    from hermes_cli import source_build
    monkeypatch.setattr(source_build, "source_build_env", lambda env=None, **kw: {**os.environ, **(env or {})})


def _make_desktop_tree(tmp_path: Path) -> Path:
    root = tmp_path / "hermes-agent"
    desktop_dir = root / "apps" / "desktop"
    desktop_dir.mkdir(parents=True)
    (desktop_dir / "package.json").write_text("{}", encoding="utf-8")
    return root


def _make_packaged_executable(root: Path, monkeypatch) -> Path:
    """Create the packaged-app path layout electron-builder emits on THIS host.

    The layout is keyed off the real ``sys.platform`` rather than a caller-
    supplied override: ``_desktop_packaged_executable_in`` resolves the executable
    through the same branch, so faking the platform here only proved the test and
    the code agreed about a host neither was running on.
    """
    desktop_dir = root / "apps" / "desktop"
    exe = desktop_dir / "release" / _packaged_exe_rel()
    exe.parent.mkdir(parents=True, exist_ok=True)
    exe.write_text("", encoding="utf-8")
    return exe


def _packaged_exe_rel() -> Path:
    """Packaged-exe path relative to electron-builder's output dir on THIS host."""
    if sys.platform == "darwin":
        return Path("mac-arm64") / "Hermes.app" / "Contents" / "MacOS" / "Hermes"
    return Path("linux-unpacked") / "hermes"


# ── Content-hash stamp tests ──────────────────────────────────────────


# ── Electron build-cache recovery tests ───────────────────────────────


# ── electronDist (re)download helper tests (#47266) ───────────────────


# --- macOS TCC-stable local signing (relaunch fixup) -----------------------


def _write_info_plist(bundle: Path, identifier: str) -> None:
    import plistlib

    info = bundle / "Contents" / "Info.plist"
    info.parent.mkdir(parents=True, exist_ok=True)
    info.write_bytes(plistlib.dumps({"CFBundleIdentifier": identifier}))


def _make_signable_app(desktop_dir: Path) -> Path:
    """Build a fake packaged Hermes.app with the pieces the signer must find."""
    ent_dir = desktop_dir / "electron"
    ent_dir.mkdir(parents=True, exist_ok=True)
    (ent_dir / "entitlements.mac.plist").write_text("<plist/>", encoding="utf-8")
    (ent_dir / "entitlements.mac.inherit.plist").write_text("<plist/>", encoding="utf-8")

    app = desktop_dir / "release" / "mac-arm64" / "Hermes.app"
    _write_info_plist(app, "com.nousresearch.hermes")
    (app / "Contents" / "MacOS").mkdir(parents=True)
    (app / "Contents" / "MacOS" / "Hermes").write_text("", encoding="utf-8")

    helper = app / "Contents" / "Frameworks" / "Hermes Helper.app"
    _write_info_plist(helper, "com.nousresearch.hermes.helper")

    framework = app / "Contents" / "Frameworks" / "Electron Framework.framework"
    _write_info_plist(framework, "com.github.Electron.framework")

    native_dir = app / "Contents" / "Resources" / "app.asar.unpacked" / "node_modules" / "pty"
    native_dir.mkdir(parents=True)
    (native_dir / "pty.node").write_text("", encoding="utf-8")
    (app / "Contents" / "Frameworks" / "chrome_crashpad_handler").write_text("", encoding="utf-8")
    return app


def _collect_codesign_calls(monkeypatch):
    calls = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(
        cli_main.shutil, "which", lambda name: "/usr/bin/codesign" if name == "codesign" else None
    )
    monkeypatch.setattr(cli_main.subprocess, "run", fake_run)
    return calls


def test_desktop_macos_local_codesign_signs_native_binaries(tmp_path, monkeypatch):
    """The standalone Mach-O pass must actually find files inside the bundle.

    Regression: an absolute-path parts check always matches the outer
    Hermes.app component, silently skipping every .node/.dylib/crashpad
    binary — codesign then rejects the outer signature (nested code unsigned).
    """
    desktop_dir = tmp_path / "apps" / "desktop"
    app = _make_signable_app(desktop_dir)
    calls = _collect_codesign_calls(monkeypatch)

    assert main_desktop._desktop_macos_local_codesign(app, desktop_dir=desktop_dir) is True

    signed = [c[-1] for c in calls if c[:3] == ["/usr/bin/codesign", "--force", "--sign"]]
    assert str(app / "Contents" / "Resources" / "app.asar.unpacked" / "node_modules" / "pty" / "pty.node") in signed
    assert str(app / "Contents" / "Frameworks" / "chrome_crashpad_handler") in signed


def test_desktop_macos_local_codesign_preserves_framework_entitlements(tmp_path, monkeypatch):
    """Hardened runtime frameworks must retain Electron's JIT entitlements."""
    desktop_dir = tmp_path / "apps" / "desktop"
    app = _make_signable_app(desktop_dir)
    calls = _collect_codesign_calls(monkeypatch)

    assert main_desktop._desktop_macos_local_codesign(app, desktop_dir=desktop_dir) is True

    framework = app / "Contents" / "Frameworks" / "Electron Framework.framework"
    framework_call = next(call for call in calls if call[-1] == str(framework))
    assert framework_call[5:7] == ["--options", "runtime"]
    assert framework_call[7:9] == [
        "--entitlements",
        str(desktop_dir / "electron" / "entitlements.mac.inherit.plist"),
    ]


@pytest.mark.platforms("macos")
def test_relaunchable_fixup_stable_identity_never_touches_keychain(tmp_path, monkeypatch):
    """A successful stable-identity re-sign must NOT delete the safeStorage item.

    Regression for review feedback on #90961: deleting the keychain item
    permanently orphans every safeStorage-backed credential (gateway token,
    native OAuth access/refresh tokens — see electron/main.ts). On the stable
    path the cert-anchored designated requirement is stable across rebuilds,
    so after the first launch the keychain ACL already matches and deleting
    the item would destroy working credentials on every update.

    ``platforms("macos")``: the fixup no-ops on non-macOS (sys.platform guard), and
    the subject is codesign against a real ``.app`` bundle layout.
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    _make_packaged_executable(root, monkeypatch)

    calls: list[list[str]] = []
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda a: False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_signing_identity", lambda: "Developer ID Application: Example"
    )
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", lambda app, **kw: True)
    monkeypatch.setattr(
        cli_main.subprocess, "run",
        lambda cmd, **kw: calls.append(list(cmd)) or subprocess.CompletedProcess(cmd, 0),
    )

    assert cli_main._desktop_macos_relaunchable_fixup(desktop_dir) is True
    assert not any("delete-generic-password" in c for c in calls)


@pytest.mark.platforms("macos")
def test_relaunchable_fixup_configured_identity_failure_never_falls_back_to_adhoc(tmp_path, monkeypatch, capsys):
    """A configured identity failing over a PUBLISHER-signed install must not degrade (#123748).

    Replacing a Team-ID installation with an ad-hoc or locally signed build swaps
    the signature anchor the keychain ACLs and TCC grants are bound against,
    orphaning safeStorage credentials. The fixup refuses, keeps the existing
    bundle, and names the remedy. (Over a locally-signed install the same
    failure retries identifier-pinned ad-hoc instead — covered by
    ``test_relaunchable_fixup_failed_identity_uses_pinned_adhoc_before_legacy``.)

    ``platforms("macos")``: the fixup no-ops on non-macOS (sys.platform guard), and
    the subject is codesign against a real ``.app`` bundle layout.
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    _make_packaged_executable(root, monkeypatch)

    calls: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(
        cli_main.shutil, "which", lambda name: "/usr/bin/codesign" if name == "codesign" else None
    )
    monkeypatch.setattr(cli_main.subprocess, "run", fake_run)
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda a: False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_signing_identity", lambda: "Hermes Local Signing")
    # The bundle being re-signed in place is publisher-signed (Team ID): a degraded
    # replacement would orphan its keychain ACLs and TCC grants.
    monkeypatch.setattr(
        main_desktop, "_macos_signature_summary",
        lambda codesign, app: {"team": "TEAMID123", "identifier": "com.nousresearch.hermes",
                               "verified": True},
    )

    def boom(*a, **kw):
        raise subprocess.CalledProcessError(1, ["codesign"])

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", boom)

    assert cli_main._desktop_macos_relaunchable_fixup(desktop_dir) is False
    # The old behavior fell through to the legacy deep ad-hoc re-sign — must not happen.
    assert not any("--deep" in c for c in calls)
    assert not any("delete-generic-password" in c for c in calls)
    out = capsys.readouterr().out
    assert "publisher-signed" in out and "no ad-hoc fallback" in out


@pytest.mark.platforms("macos")
def test_relaunchable_fixup_configured_identity_success_still_signs(tmp_path, monkeypatch):
    """A configured identity that signs successfully keeps the working path (#123748)."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    _make_packaged_executable(root, monkeypatch)

    calls: list[list[str]] = []
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda a: False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_signing_identity", lambda: "Hermes Local Signing")

    def fake_local_codesign(app, *, desktop_dir, identity):
        calls.append(["local-codesign", identity])
        return True

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", fake_local_codesign)
    monkeypatch.setattr(
        cli_main.subprocess, "run",
        lambda cmd, **kw: calls.append(list(cmd)) or subprocess.CompletedProcess(cmd, 0),
    )

    assert cli_main._desktop_macos_relaunchable_fixup(desktop_dir) is True
    assert ["local-codesign", "Hermes Local Signing"] in calls
    assert not any("--deep" in c for c in calls)
    assert not any("delete-generic-password" in c for c in calls)


@pytest.mark.platforms("macos")
def test_promote_staged_desktop_app_refuses_an_unsigned_staging(tmp_path, monkeypatch, capsys):
    """A fixup refusal must stop the promotion, not just log (#123748 review).

    ``_promote_staged_desktop_app`` used to call the fixup for its side effect and
    discard the False, so a configured identity that failed still promoted a staged
    bundle whose signature was never established over the live app. The refusal now
    follows the same previous-app-kept error path as the integrity check.
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    staging = desktop_dir / "release" / ".staging-update"
    exe = _make_packaged_executable(root, monkeypatch)
    # Re-create the same layout inside the staging dir the promoter scans.
    staged_exe = staging / exe.relative_to(exe.parents[4])
    staged_exe.parent.mkdir(parents=True, exist_ok=True)
    staged_exe.write_bytes(exe.read_bytes())

    swapped: list[Path] = []

    def fake_fixup(dir_, *, publisher_signing_configured=None, release_dir=None):
        return False  # the refusal under test

    def fake_swap(dir_, st_):
        swapped.append(st_)

    monkeypatch.setattr(main_desktop, "_desktop_macos_relaunchable_fixup", fake_fixup)
    monkeypatch.setattr(main_desktop, "_swap_staged_desktop_app", fake_swap)

    with pytest.raises(RuntimeError, match="previous desktop app"):
        main_desktop._promote_staged_desktop_app(desktop_dir, staging)
    assert not swapped, "the live app must not be swapped when signing was refused"
    assert not staging.exists(), "the refused staging is discarded"
    out = capsys.readouterr().out
    assert "not promoting" in out


@pytest.mark.platforms("macos")
def test_relaunchable_fixup_legacy_adhoc_failure_never_touches_keychain(tmp_path, monkeypatch):
    """A failed fallback re-sign must preserve the keychain item (no deletion).

    Regression for review feedback on #90961: the fallback previously deleted
    the safeStorage item unconditionally, even when ``codesign`` failed
    (``check=False`` result was ignored). A failed recovery can permanently
    orphan gateway and native OAuth credentials without producing a verified
    successor app/key identity. The fixup must check the codesign result,
    run strict verification, and leave the keychain untouched on failure.

    ``platforms("macos")``: the fixup no-ops on non-macOS (sys.platform guard), and
    the subject is codesign against a real ``.app`` bundle layout.
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    exe = _make_packaged_executable(root, monkeypatch)
    app = exe.parents[2]

    calls: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        # First subprocess call is the xattr clear (exit 0); the deep sign
        # fails with a non-zero exit.
        if cmd[:2] == ["/usr/bin/codesign", "--force"]:
            return subprocess.CompletedProcess(cmd, 1)
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(
        cli_main.shutil, "which", lambda name: "/usr/bin/codesign" if name == "codesign" else None
    )
    monkeypatch.setattr(cli_main.subprocess, "run", fake_run)
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda a: False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_signing_identity", lambda: None)

    def boom(*a, **kw):
        raise subprocess.CalledProcessError(1, ["codesign"])

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", boom)

    assert cli_main._desktop_macos_relaunchable_fixup(desktop_dir) is False
    assert ["/usr/bin/codesign", "--force", "--deep", "--sign", "-", str(app)] in calls
    assert not any("--verify" in c for c in calls)
    assert not any("delete-generic-password" in c for c in calls)


@pytest.mark.platforms("macos")
def test_relaunchable_fixup_legacy_adhoc_success_still_verifies_and_never_deletes(tmp_path, monkeypatch):
    """A successful fallback re-sign runs strict verification, no deletion.

    The legacy ad-hoc fallback signs, verifies with
    ``codesign --verify --deep --strict``, and leaves the safeStorage keychain
    item untouched. The keychain prompt macOS shows instead is recoverable
    ("Always Allow" updates the ACL partition list and preserves the key);
    deletion is not.

    ``platforms("macos")``: the fixup no-ops on non-macOS (sys.platform guard), and
    the subject is codesign against a real ``.app`` bundle layout.
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    monkeypatch.setattr(cli_main, "PROJECT_ROOT", root)
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    exe = _make_packaged_executable(root, monkeypatch)
    app = exe.parents[2]

    calls: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(
        cli_main.shutil, "which", lambda name: "/usr/bin/codesign" if name == "codesign" else None
    )
    monkeypatch.setattr(cli_main.subprocess, "run", fake_run)
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda a: False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_local_signing_identity", lambda: None)

    def boom(*a, **kw):
        raise subprocess.CalledProcessError(1, ["codesign"])

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", boom)

    assert cli_main._desktop_macos_relaunchable_fixup(desktop_dir) is True
    assert ["/usr/bin/codesign", "--force", "--deep", "--sign", "-", str(app)] in calls
    assert ["/usr/bin/codesign", "--verify", "--deep", "--strict", str(app)] in calls
    assert not any("delete-generic-password" in c for c in calls)


def test_relaunchable_fixup_failed_identity_uses_pinned_adhoc_before_legacy(tmp_path, monkeypatch):
    """A locked keychain must not skip identifier-pinned ad-hoc for cdhash-only.

    ``desktop.macos_signing_identity`` fails over SSH (login keychain locked).
    The next try is the same inside-out signer with ``identity="-"``, which
    keeps the identifier designated requirement and entitlements. Legacy
    ``codesign --deep --sign -`` is only the last resort (#121857).
    """
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    exe = desktop_dir / "release" / "mac-arm64" / "Hermes.app" / "Contents" / "MacOS" / "Hermes"
    exe.parent.mkdir(parents=True)
    exe.write_text("", encoding="utf-8")

    monkeypatch.setattr(sys, "platform", "darwin")
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda _app: False)
    monkeypatch.setattr(
        main_desktop, "_desktop_macos_local_signing_identity", lambda: "Hermes Local Signing",
    )

    seen: list[str] = []

    def fake_codesign(_app, *, desktop_dir, identity="-"):
        seen.append(identity)
        if identity != "-":
            raise subprocess.CalledProcessError(1, ["codesign", "--sign", identity])
        return True

    calls: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", fake_codesign)
    monkeypatch.setattr(
        main_desktop.shutil, "which",
        lambda name: "/usr/bin/codesign" if name == "codesign" else None,
    )
    monkeypatch.setattr(main_desktop.subprocess, "run", fake_run)

    assert main_desktop._desktop_macos_relaunchable_fixup(desktop_dir) is True
    assert seen == ["Hermes Local Signing", "-"]
    assert not any(cmd[:5] == ["/usr/bin/codesign", "--force", "--deep", "--sign", "-"] for cmd in calls)


def test_relaunchable_fixup_legacy_when_pinned_adhoc_also_fails(tmp_path, monkeypatch):
    """Legacy deep ad-hoc still runs when identifier-pinned signing fails too."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    exe = desktop_dir / "release" / "mac-arm64" / "Hermes.app" / "Contents" / "MacOS" / "Hermes"
    exe.parent.mkdir(parents=True)
    exe.write_text("", encoding="utf-8")
    app = exe.parents[2]

    monkeypatch.setattr(sys, "platform", "darwin")
    monkeypatch.delenv("CSC_LINK", raising=False)
    monkeypatch.delenv("APPLE_SIGNING_IDENTITY", raising=False)
    monkeypatch.setattr(main_desktop, "_desktop_macos_has_valid_real_signature", lambda _app: False)
    monkeypatch.setattr(
        main_desktop, "_desktop_macos_local_signing_identity", lambda: "Hermes Local Signing",
    )

    seen: list[str] = []

    def fake_codesign(_app, *, desktop_dir, identity="-"):
        seen.append(identity)
        raise subprocess.CalledProcessError(1, ["codesign", "--sign", identity])

    calls: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(main_desktop, "_desktop_macos_local_codesign", fake_codesign)
    monkeypatch.setattr(
        main_desktop.shutil, "which",
        lambda name: "/usr/bin/codesign" if name == "codesign" else None,
    )
    monkeypatch.setattr(main_desktop.subprocess, "run", fake_run)

    assert main_desktop._desktop_macos_relaunchable_fixup(desktop_dir) is True
    assert seen == ["Hermes Local Signing", "-"]
    assert ["/usr/bin/codesign", "--force", "--deep", "--sign", "-", str(app)] in calls


# ---------------------------------------------------------------------------
# #86443: stage-and-swap — a failed Desktop rebuild must never remove the
# working app. electron-builder packs IN PLACE (before-pack.mjs wipes
# release/<unpacked> first), so the build now packs into a staging dir and only
# renames it over release/ after the staged result verifies.
# ---------------------------------------------------------------------------


def test_swap_staged_desktop_app_promotes_staged_tree_and_drops_previous(tmp_path):
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")
    staging = main_desktop._desktop_staging_dir(desktop_dir)
    staged_exe = staging / _packaged_exe_rel()
    staged_exe.parent.mkdir(parents=True)
    staged_exe.write_text("new", encoding="utf-8")

    promoted = main_desktop._swap_staged_desktop_app(desktop_dir, staging)

    assert promoted == live_exe
    assert live_exe.read_text(encoding="utf-8") == "new"
    assert not staging.exists()
    assert sorted(p.name for p in (desktop_dir / "release").iterdir()) == [_packaged_exe_rel().parts[0]]


def test_swap_staged_desktop_app_without_staged_exe_keeps_live_app(tmp_path):
    """Zero-exit pack that produced nothing: live app untouched, staging gone."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")
    staging = main_desktop._desktop_staging_dir(desktop_dir)
    (staging / "linux-unpacked" / "resources").mkdir(parents=True)  # partial tree, no exe

    assert main_desktop._swap_staged_desktop_app(desktop_dir, staging) is None
    assert live_exe.read_text(encoding="utf-8") == "old"
    assert not staging.exists()


def test_swap_staged_desktop_app_rolls_back_when_second_rename_fails(tmp_path, monkeypatch):
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")
    staging = main_desktop._desktop_staging_dir(desktop_dir)
    staged_exe = staging / _packaged_exe_rel()
    staged_exe.parent.mkdir(parents=True)
    staged_exe.write_text("new", encoding="utf-8")

    real_rename = cli_main.os.rename
    calls = {"n": 0}

    def flaky_rename(src, dst):
        calls["n"] += 1
        if calls["n"] == 2:  # staged → live
            raise OSError("EXDEV simulated")
        return real_rename(src, dst)

    monkeypatch.setattr(cli_main.os, "rename", flaky_rename)
    assert main_desktop._swap_staged_desktop_app(desktop_dir, staging) is None
    assert live_exe.read_text(encoding="utf-8") == "old"
    assert not (live_exe.parent.parent / (live_exe.parent.name + ".previous")).exists()


def test_swap_staged_desktop_app_stops_live_renderer_before_rename(tmp_path):
    """#109643: a renderer alive through the promotion rename keeps fetching its
    old hashed chunks from disk and dies on the next lazy import — the swap must
    ask for running desktop processes to stop on EVERY platform."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")
    staging = main_desktop._desktop_staging_dir(desktop_dir)
    staged_exe = staging / _packaged_exe_rel()
    staged_exe.parent.mkdir(parents=True)
    staged_exe.write_text("new", encoding="utf-8")

    with patch("hermes_cli.main_desktop._stop_desktop_processes_locking_build",
               return_value=[4321]) as stop:
        promoted = main_desktop._swap_staged_desktop_app(desktop_dir, staging)

    assert promoted == live_exe
    stop.assert_called_once_with(desktop_dir, also_posix=True)


def test_stop_desktop_processes_locking_build_posix_swap_bypasses_early_return(tmp_path, monkeypatch):
    """#109643: also_posix=True must run the scan on POSIX (the default pack-time
    call stays Windows-only — the staging pack never touches the live tree)."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")

    class _FakeProc:
        def __init__(self, pid, exe):
            self.info = {"pid": pid, "exe": exe}
            self.pid = pid

        def terminate(self):
            return None

    target = _FakeProc(100, str(live_exe))
    outsider = _FakeProc(200, "/usr/bin/unrelated")

    class _FakePsutil:
        @staticmethod
        def process_iter(attrs):
            return [target, outsider]

        @staticmethod
        def wait_procs(victims, timeout=5):
            return [], []

    monkeypatch.setitem(sys.modules, "psutil", _FakePsutil)

    assert main_desktop._stop_desktop_processes_locking_build(desktop_dir) == []
    assert main_desktop._stop_desktop_processes_locking_build(desktop_dir, also_posix=True) == [100]


def _stop_spares_the_desktop_driving_this_update(tmp_path, monkeypatch, *, also_posix):
    """A Desktop's own process tree runs this update (a historical Desktop's piped
    `hermes update` child, or the launch-time tail its backend runs). Stopping that
    Desktop kills the update with it. Its renderer/GPU/zygote helpers run the same
    exe but are not our ancestors; stopping them leaves a main process that can
    neither draw nor quit. Only an unrelated Desktop from the same release tree is
    stopped."""
    root = _make_desktop_tree(tmp_path)
    desktop_dir = root / "apps" / "desktop"
    live_exe = desktop_dir / "release" / _packaged_exe_rel()
    live_exe.parent.mkdir(parents=True)
    live_exe.write_text("old", encoding="utf-8")

    class _FakeProc:
        def __init__(self, pid, exe, children=()):
            self.info = {"pid": pid, "exe": exe}
            self.pid = pid
            self._children = list(children)

        def exe(self):
            return self.info["exe"]

        def children(self, recursive=False):
            assert recursive
            return self._children

        def terminate(self):
            return None

    renderer = _FakeProc(101, str(live_exe))
    gpu = _FakeProc(102, str(live_exe))
    driver = _FakeProc(100, str(live_exe), children=[renderer, gpu])
    # A non-Desktop ancestor's tree (think init) must not spare everything.
    shell = _FakeProc(1, "/usr/bin/bash", children=[driver, renderer, gpu, _FakeProc(300, str(live_exe))])
    other = shell._children[-1]

    class _FakePsutil:
        @staticmethod
        def Process(pid):
            assert pid == os.getpid()
            return types.SimpleNamespace(parents=lambda: [driver, shell])

        @staticmethod
        def process_iter(attrs):
            return [driver, renderer, gpu, other]

        @staticmethod
        def wait_procs(victims, timeout=5):
            return [], []

    monkeypatch.setitem(sys.modules, "psutil", _FakePsutil)

    assert main_desktop._stop_desktop_processes_locking_build(desktop_dir, also_posix=also_posix) == [300]


@pytest.mark.platforms("posix")
def test_posix_swap_spares_the_desktop_driving_this_update(tmp_path, monkeypatch):
    """A historical Desktop runs `hermes update` as a piped child and relaunches
    itself afterwards; stopping it breaks the update's stdout (EPIPE)."""
    _stop_spares_the_desktop_driving_this_update(tmp_path, monkeypatch, also_posix=True)


