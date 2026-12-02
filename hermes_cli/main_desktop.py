"""Desktop (Electron) app as an update product: build/stamp, stage-and-swap pack, macOS signing.

Split out of ``hermes_cli/main.py``. Names that still live in main (``PROJECT_ROOT``, ...)
are imported lazily inside the functions that use them (avoids an import cycle).
"""

import logging
import contextlib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time as _time_mod

from pathlib import Path
from typing import Optional

# Log-record parity with the origin module.
logger = logging.getLogger("hermes_cli.main")

_PREVIOUS_APP_KEPT = "  ↩ The previous desktop app was left untouched and still works."


def _desktop_dist_exists(desktop_dir: Path) -> bool:
    """Return True when a local desktop renderer build is present."""
    return (desktop_dir / "dist" / "index.html").exists()


def _renderer_bundle_dir(desktop_dir: Path, *, source_mode: bool) -> Optional[Path]:
    """The renderer ``dist`` a launch loads: ``apps/desktop/dist`` in source mode, else the
    ``app.asar.unpacked/dist`` copy (the only real directory, and the one an interrupted replace tears)."""
    if source_mode:
        return desktop_dir / "dist"

    resources = _packaged_resources_dir(desktop_dir)
    return None if resources is None else resources / "app.asar.unpacked" / "dist"


def _packaged_resources_dir(desktop_dir: Path) -> Optional[Path]:
    """The packaged app's ``resources`` dir (renderer bundle, baked ``install-stamp.json``)."""
    executable = _desktop_packaged_executable(desktop_dir)
    if executable is None:
        return None
    # macOS: …/Hermes.app/Contents/MacOS/Hermes → …/Contents/Resources
    return executable.parent.parent / "Resources" if sys.platform == "darwin" else executable.parent / "resources"


# The module files the renderer fetches before any app code runs: Vite emits
# them as `<script type="module" src>` plus `<link rel="modulepreload" href>`.
_HTML_TAG_WITH_URL = re.compile(r"""<(?:script|link)\b[^>]*\b(?:src|href)=["']([^"']+)["'][^>]*>""", re.IGNORECASE)

_MODULE_TAG = re.compile(r"""\btype=["']module["']|\brel=["']modulepreload["']""", re.IGNORECASE)


def _renderer_bundle_torn(dist_dir: Path) -> bool:
    """True when ``index.html`` names hashed module chunks that aren't there.

    A replace interrupted by locked files leaves index and ``assets/`` from
    different generations; the app dies on its first lazy import while the
    SOURCE-tree stamp still matches, so no rebuild fixes it. Conservative: an
    unreadable index or one naming nothing checkable is NOT torn.
    """
    try:
        html = (dist_dir / "index.html").read_text(encoding="utf-8-sig", errors="replace")
    except OSError:
        return False

    for match in _HTML_TAG_WITH_URL.finditer(html):
        href = match.group(1)
        # Absolute/CDN URLs aren't part of this bundle's generation.
        if not _MODULE_TAG.search(match.group(0)) or re.match(r"^[a-z]+:|^//", href, re.IGNORECASE):
            continue
        rel = href.split("?", 1)[0].split("#", 1)[0].lstrip("./")
        if rel and not (dist_dir / rel).exists():
            return True

    return False


def _packaged_node_pty_missing(dist_dir: Path) -> bool:
    """True when the packaged node-pty has no native binary for this OS.

    The main process requires node-pty at startup, so such a package dies
    before any window opens while the source stamp still matches (#62462).
    Same places node-pty's loader and stage-native-deps.mjs look. Conservative:
    a package without node-pty at all is not judged here.
    """
    root = dist_dir / "node_modules" / "node-pty"
    if not (root / "package.json").is_file():
        return False

    native_dirs = [root / "build" / "Release", *(root / "prebuilds").glob(f"{sys.platform}-*")]
    return not any(next(d.rglob("*.node"), None) for d in native_dirs if d.is_dir())


def _desktop_build_needed(desktop_dir: Path, project_root: Path, *, source_mode: bool) -> bool:
    """True when the desktop build output is stale, missing, torn, or built in the other mode."""
    if source_mode:
        if not _desktop_dist_exists(desktop_dir):
            return True
    elif _desktop_packaged_executable(desktop_dir) is None:
        return True

    # A torn bundle is stale no matter what the stamp says: the hash describes
    # the intact SOURCE tree, not the half-replaced output.
    dist_dir = _renderer_bundle_dir(desktop_dir, source_mode=source_mode)
    if dist_dir is not None and _renderer_bundle_torn(dist_dir):
        print(f"  ⚠ A previous update left the desktop bundle incomplete ({dist_dir}); rebuilding it")
        return True

    if not source_mode and dist_dir is not None and _packaged_node_pty_missing(dist_dir):
        print("  ⚠ The packaged desktop app has no node-pty native binary; rebuilding it")
        return True

    from hermes_cli.source_build import source_product_current

    return dist_dir is None or not source_product_current(project_root, "desktop", dist_dir)


def _packaged_desktop_current_for_head(desktop_dir: Path, project_root: Path) -> bool:
    """True when the packaged app was built from HEAD and none of its inputs changed since.

    Freshness alone cannot answer this for an update: the baked ``install-stamp.json`` is a
    desktop input that only the build itself rewrites, so after a pull that touched no other
    desktop input the receipt still reads current while the app names the previous commit.
    The commit the packaged app actually ships is the missing half; anything unreadable
    means "build".
    """
    resources = _packaged_resources_dir(desktop_dir)
    if resources is None:
        return False
    from hermes_cli.steward import read_install_stamp
    from hermes_cli.version_info import _run_git

    commit = read_install_stamp(resources).get("commit")
    if not isinstance(commit, str) or commit != _run_git(project_root, "rev-parse", "HEAD"):
        return False
    return not _desktop_build_needed(desktop_dir, project_root, source_mode=False)


def _desktop_packaged_executable(desktop_dir: Path) -> Optional[Path]:
    """Return the current platform's unpacked Electron app executable."""
    return _desktop_packaged_executable_in(desktop_dir / "release")


def _desktop_packaged_executable_in(release_dir: Path) -> Optional[Path]:
    """The unpacked Electron app executable under *release_dir* (live ``release`` or a staging dir).

    *release_dir* is electron-builder's ``directories.output`` — the live ``apps/desktop/release`` or a
    stage-and-swap staging dir (#86443).
    """
    if sys.platform == "darwin":
        candidates = list(release_dir.glob("mac*/Hermes.app/Contents/MacOS/Hermes"))
    else:
        candidates = [
            release_dir / d / n for d in ("linux-unpacked", "linux-arm64-unpacked") for n in ("hermes", "Hermes")
        ]

    existing = [p for p in candidates if p.exists()]
    if not existing:
        return None
    return max(existing, key=lambda p: p.stat().st_mtime)


# ─── Desktop stage-and-swap pack (#86443) ─────────────────────────────────── electron-builder packs IN
# PLACE: before-pack.mjs wipes ``release/<platform>- unpacked`` (or the mac ``Hermes.app``) and the Electron
# unpack + asar + rename then rebuild it. Any failure after that wipe — corrupt cached zip, blocked
# download, missing dep, disk full — leaves the user with NO app, and ``hermes update`` used to report
# "partially complete" over an empty release/. Fix the class, not the predicate: build into a STAGING output
# dir next to release/, verify the staged result, and only then swap it over the live tree with renames. On
# any failure the live app is untouched.
_DESKTOP_STAGING_PREFIX = ".staging-"

_DESKTOP_PREVIOUS_SUFFIX = ".previous"

# A real-time file scanner (AV/EDR) holds a short exclusive handle on a freshly packed
# release/win-unpacked tree; the promotion rename then fails with a sharing violation
# (WinError 32 / 5 -> PermissionError) and succeeds a moment later on identical input (#112544).
# Only PermissionError is retried: EXDEV/ENOENT-class failures are permanent.
_DESKTOP_SWAP_RENAME_RETRY_DELAYS_S = (0.5, 1.0, 1.0, 1.0)


def _rename_riding_out_file_lock(src: Path, dst: Path) -> None:
    """``os.rename`` that retries a transient PermissionError with bounded backoff; re-raises the last one."""
    for attempt, delay in enumerate(_DESKTOP_SWAP_RENAME_RETRY_DELAYS_S, start=1):
        try:
            os.rename(src, dst)
            return
        except PermissionError as exc:
            logger.warning(
                "desktop promotion rename %s -> %s hit a file lock (attempt %d/%d), retrying in %.1fs: %s",
                src.name, dst.name, attempt, len(_DESKTOP_SWAP_RENAME_RETRY_DELAYS_S) + 1, delay, exc,
            )
            _time_mod.sleep(delay)
    os.rename(src, dst)


def _desktop_staging_dir(desktop_dir: Path) -> Path:
    """Fresh staging dir ``apps/desktop/.staging-<pid>-<ts>``: a sibling of ``release/`` (same fs → the
    swap is a rename) but not inside it, so ``release/*-unpacked`` globs never see it. Sweeps leftovers."""
    for stale in desktop_dir.glob(f"{_DESKTOP_STAGING_PREFIX}*"):
        shutil.rmtree(stale, ignore_errors=True)
    return desktop_dir / f"{_DESKTOP_STAGING_PREFIX}{os.getpid()}-{int(_time_mod.time())}"


def _desktop_unpacked_root(exe: Path, release_dir: Path) -> Path:
    """The dir directly under *release_dir* holding *exe* (electron-builder's ``appOutDir``, swapped whole)."""
    unpacked = exe
    while unpacked.parent != release_dir:
        if unpacked.parent == unpacked:
            raise ValueError(f"{exe} is not under {release_dir}")
        unpacked = unpacked.parent
    return unpacked


def _recover_interrupted_swap(live: Path, aside: Path) -> None:
    """Finish a swap that died between its two renames before starting a new one: a missing
    ``live`` with its ``aside`` copy present means the previous app was moved out and nothing
    moved in, so put it back; otherwise ``aside`` is leftover. Deleting ``aside`` first (as the
    swappers used to) destroyed the only remaining copy of the app."""
    if not live.exists() and aside.is_dir():
        try:
            aside.rename(live)
            logger.warning("restored %s from an interrupted desktop app swap", live)
            return
        except OSError as exc:
            logger.warning("could not restore %s from %s: %s", live, aside, exc)
            return
    shutil.rmtree(aside, ignore_errors=True)


def _move_live_app_aside(live_root: Path, previous: Path, held_by: Optional[list], consent) -> None:
    """First swap rename. On Windows a refusal names the programs whose working folder is inside
    ``live_root``, the folder being renamed (#101789), and retries once only after the user
    consented to closing them. A program in a sibling folder (``win-arm64-unpacked``) does not
    block this rename, so it is neither named nor offered for closing."""
    try:
        _rename_riding_out_file_lock(live_root, previous)
        return
    except PermissionError:
        if sys.platform != "win32":
            raise
        from hermes_cli.desktop_release_holders import find_release_cwd_holders, release_after_refused_rename
        holders, closed = release_after_refused_rename(live_root, consent=consent)
        if not closed:
            if held_by is not None:
                held_by.extend(holders)
            raise
    try:
        _rename_riding_out_file_lock(live_root, previous)
    except PermissionError:
        if held_by is not None:
            held_by.extend(find_release_cwd_holders(live_root))
        raise


def _swap_staged_desktop_app(
    desktop_dir: Path, staging_dir: Path, *, held_by: Optional[list] = None,
) -> Optional[Path]:
    """Promote a VERIFIED staged pack over ``release/`` by two renames (live → ``.previous``, staged →
    live); a failure between them rolls back. Returns the live exe or None (live app kept). Never raises.
    ``held_by`` collects the named programs that blocked the swap (Windows cwd holders)."""
    from hermes_cli.desktop_release_holders import take_consent
    from hermes_cli.update_receipt import _launcher_correlation_id
    release_dir = desktop_dir / "release"
    # A "close and retry" consent covers this one attempt of the run it was given for (#101789).
    consent = take_consent(release_dir, _launcher_correlation_id())
    staged_exe = _desktop_packaged_executable_in(staging_dir)
    if staged_exe is None:
        shutil.rmtree(staging_dir, ignore_errors=True)
        return None
    try:
        staged_root = _desktop_unpacked_root(staged_exe, staging_dir)
        live_root = release_dir / staged_root.name
        previous = release_dir / (staged_root.name + _DESKTOP_PREVIOUS_SUFFIX)
        release_dir.mkdir(parents=True, exist_ok=True)
        _recover_interrupted_swap(live_root, previous)
        moved_aside = live_root.exists()
        if moved_aside:
            # A Desktop may have reopened during the long packaging step (Windows lock) or
            # never exited at all (a manual `hermes update`/`hermes desktop` run does not
            # wait for it — only the update hand-offs do). Either way a renderer alive
            # past the rename below keeps fetching its old hashed chunks from disk and
            # dies on the next lazy import, so stop it on every platform (#109643).
            stopped = _stop_desktop_processes_locking_build(desktop_dir, also_posix=True)
            if stopped:
                logger.info("stopped desktop processes before staged app promotion: %s", stopped)
            _move_live_app_aside(live_root, previous, held_by, consent)
        try:
            _rename_riding_out_file_lock(staged_root, live_root)
        except OSError:
            if moved_aside:
                _rename_riding_out_file_lock(previous, live_root)  # restore; live app back as it was
            raise
        if moved_aside:
            shutil.rmtree(previous, ignore_errors=True)
    except (OSError, ValueError) as exc:
        logger.warning("desktop stage-and-swap failed, live app kept: %s", exc)
        return None
    finally:
        shutil.rmtree(staging_dir, ignore_errors=True)
    return live_root / staged_exe.relative_to(staged_root)


def _discard_desktop_staging(staging_dir: Path) -> None:
    shutil.rmtree(staging_dir, ignore_errors=True)


def _runs_from(proc, release_dir: Path) -> bool:
    """True when *proc*'s executable lives inside *release_dir* (False when it cannot be read)."""
    try:
        return release_dir in Path(proc.exe()).resolve().parents
    except Exception:
        return False


def _desktop_ancestor_in(desktop_dir: Path) -> Optional[int]:
    """PID of a Desktop from this build's ``release`` tree that is one of OUR ancestors, else None.

    That Desktop is running this process (its backend's launch-time update tail, or a
    `hermes update` it spawned). On Windows it holds the exe lock the promotion rename
    needs, and it cannot be stopped without killing this process first. Never raises."""
    try:
        import psutil
        release_dir = (desktop_dir / "release").resolve()
        ancestors = list(psutil.Process(os.getpid()).parents())
    except Exception:
        return None
    for parent in ancestors:
        if _runs_from(parent, release_dir):
            return int(parent.pid)
    return None


def _stop_desktop_processes_locking_build(desktop_dir: Path, *, also_posix: bool = False) -> list[int]:
    """Terminate a running desktop app whose exe lives INSIDE this build's ``release`` tree.

    Windows needs it everywhere: the exe lock makes the pack die with ``Access is denied``.
    POSIX can rename a running app's files away, so the pack itself needs no stop — but a
    renderer left alive through the stage-and-swap promotion keeps fetching its OLD hashed
    chunks by path after the swap and dies on the next lazy import (#109643), so the swap
    point passes ``also_posix=True``. Never raises; returns the PIDs asked to stop."""
    if sys.platform != "win32" and not also_posix:
        return []
    try:
        import psutil
        release_dir = (desktop_dir / "release").resolve()
    except Exception:
        return []
    if not release_dir.is_dir():
        return []

    me = os.getpid()
    # Never stop a Desktop that is one of OUR ancestors, on any platform: this
    # process lives in its tree. A historical Desktop (v2026.7.1 Linux in-app
    # update) runs `hermes update` as a child with piped stdout/stderr and owns
    # the post-update rebuild and relaunch. Killing it breaks those pipes (EPIPE
    # fails the update) and leaves nobody to relaunch. On Windows the same holds
    # for the launch-time tail a Desktop's own backend runs
    # (venv_sync._finish_source_update): stopping that Desktop took the whole
    # tree down with it before the tail could clear its markers, so every
    # launch repeated it (#123499). The exe lock that stop was meant to free
    # cannot be freed by the process that holds it alive; build_prepared_desktop
    # skips that doomed build instead (_desktop_ancestor_in).
    #
    # Spare that Desktop's whole process tree, not just its main process. Its
    # zygote, renderer, GPU and network-service helpers run the same release
    # exe but are siblings of us, not ancestors. Stopping them leaves a main
    # process with no renderer. It cannot draw its update overlay, relaunch, or
    # quit, so it outlives the update forever. (That is the v2026.7.1 Linux
    # in-app update E2E: the receipt succeeds and then the app hangs.)
    spared: set[int] = set()
    try:
        ancestors = list(psutil.Process(me).parents())
    except Exception:
        ancestors = []
    for parent in ancestors:
        spared.add(parent.pid)
        # Only a Desktop ancestor's descendants. Every process descends from
        # init, so sparing all ancestors' trees would spare everything.
        if not _runs_from(parent, release_dir):
            continue
        with contextlib.suppress(Exception):
            spared.update(child.pid for child in parent.children(recursive=True))
    victims = []
    try:
        proc_iter = psutil.process_iter(["pid", "exe"])
    except Exception:
        return []
    for proc in proc_iter:
        try:
            info = proc.info
            pid = info.get("pid")
            exe = info.get("exe")
            if not exe or pid is None or pid == me or pid in spared:
                continue
            exe_path = Path(exe).resolve()
        except Exception:
            continue
        if release_dir in exe_path.parents:
            victims.append(proc)

    stopped: list[int] = []
    for proc in victims:
        try:
            proc.terminate()
            stopped.append(int(proc.pid))
        except Exception:
            continue
    if stopped:
        # Wait for the handles (and thus the file locks) to actually release.
        with contextlib.suppress(Exception):
            _, alive = psutil.wait_procs(victims, timeout=5)
            killed = []
            for proc in alive:
                try:
                    proc.kill()
                    killed.append(proc)
                except Exception:
                    continue
            if killed:
                psutil.wait_procs(killed, timeout=5)
    return stopped


def _desktop_macos_bundle_id(bundle: Path) -> Optional[str]:
    """Return a bundle/framework CFBundleIdentifier for local macOS signing."""
    import plistlib
    info = bundle / "Contents" / "Info.plist"
    if not info.exists() and bundle.suffix == ".framework":
        candidates = list(bundle.glob("Versions/*/Resources/Info.plist")) + list(
            bundle.glob("Resources/Info.plist"))
        if candidates:
            info = candidates[0]
    if not info.exists():
        return None
    try:
        data = plistlib.loads(info.read_bytes())
    except Exception:
        return None
    ident = data.get("CFBundleIdentifier")
    return str(ident) if ident else None


def _desktop_macos_local_signing_identity() -> Optional[str]:
    """``desktop.macos_signing_identity`` — a persistent (even self-signed) code-signing cert anchors
    the Designated Requirement and keeps TCC grants stable across rebuilds. Unset → ad-hoc."""
    if sys.platform != "darwin":
        return None
    try:
        from hermes_cli.config import load_config
        desktop = load_config().get("desktop", {})
        if not isinstance(desktop, dict):
            return None
        identity = desktop.get("macos_signing_identity")
        if not isinstance(identity, str):
            return None
        return identity.strip() or None
    except Exception as exc:
        print(
            "  (warning: could not load desktop.macos_signing_identity: "
            f"{exc}; falling back to ad-hoc signing)"
        )
        return None


def _codesign_verify(codesign: str, app: Path, **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(  # noqa: PLW1510 -- forwarding wrapper: callers pass subprocess kwargs via **kwargs (check may arrive through it); an explicit check=False would raise TypeError
        [codesign, "--verify", "--deep", "--strict", str(app)], capture_output=True, **kwargs)


def _macos_signature_summary(codesign: str, app: Path) -> Optional[dict]:
    """Best-effort signing identity of a ``.app`` bundle: ``{team, identifier, verified}``.

    ``None`` when the bundle has no readable signature (``codesign -dv`` fails — e.g. an
    unsigned bundle). ``team``/``identifier`` are ``None`` when the signature lacks them
    (ad-hoc signatures report ``TeamIdentifier=not set``); ``verified`` is the strict
    ``--verify --deep --strict`` result. Never raises.
    """
    try:
        info = subprocess.run(
            [codesign, "-dv", str(app)], check=False, capture_output=True,
            text=True, encoding="utf-8", errors="replace")
    except Exception:
        return None
    output = f"{info.stdout}\n{info.stderr}"
    if info.returncode != 0:
        return None

    def field(key: str) -> Optional[str]:
        for line in output.splitlines():
            if line.startswith(f"{key}="):
                return line[len(key) + 1:].strip() or None
        return None

    team = field("TeamIdentifier")
    return {
        "team": None if team in (None, "not set") else team,
        "identifier": field("Identifier"),
        "verified": _codesign_verify(codesign, app, check=False).returncode == 0,
    }


def _macos_signing_downgrade_error(installed: dict, rebuilt: Optional[dict]) -> Optional[str]:
    """Reason to refuse swapping a publisher-signed installed app for ``rebuilt``, or None.

    #123748: replacing a Developer ID (Team ID) installation with a locally signed or
    ad-hoc rebuild — or any bundle whose signing identity or bundle identifier differs —
    invalidates the code-hash-bound keychain ACLs the app's safeStorage credentials are
    encrypted under and resets TCC grants. Ad-hoc-to-ad-hoc replacement (the local
    development flow) is untouched. ``installed`` is a ``_macos_signature_summary`` dict;
    ``rebuilt`` is None when the rebuilt bundle has no readable signature.
    """
    if not installed["team"]:
        return None
    if rebuilt is None or not rebuilt["team"]:
        return (f"publisher-signed app (Team ID {installed['team']}) would be replaced by a "
                "locally signed or unreadable build; kept the existing app. To update it, "
                "sign the rebuild with the publisher identity (CSC_LINK / "
                "APPLE_SIGNING_IDENTITY) and update again.")
    if rebuilt["team"] != installed["team"]:
        return (f"publisher Team ID {installed['team']} does not match rebuilt "
                f"{rebuilt['team']}; kept the existing app. Check the signing identity "
                f"in desktop.macos_signing_identity and update again.")
    if (installed["identifier"] and rebuilt["identifier"]
            and installed["identifier"] != rebuilt["identifier"]):
        return (f"bundle identifier {installed['identifier']!r} does not match rebuilt "
                f"{rebuilt['identifier']!r}; kept the existing app. Align the build's "
                f"bundle identifier and update again.")
    if not rebuilt["verified"]:
        return ("rebuilt bundle failed strict signature verification; kept the existing "
                "app. Re-run the build; if it persists, inspect with `codesign -vvv`.")
    return None


def _desktop_macos_has_valid_real_signature(app: Path) -> bool:
    """True when the bundle has an intact Team-ID signature, so the fixup never clobbers a notarized
    build with ad-hoc (resets TCC). A STALE real signature fails --verify → False → repairable."""
    codesign = shutil.which("codesign")
    if not codesign:
        return False
    try:
        info = subprocess.run(
            [codesign, "-dv", str(app)], check=False, capture_output=True, text=True, encoding="utf-8", errors="replace")
        output = f"{info.stdout}\n{info.stderr}"
        if info.returncode != 0 or "TeamIdentifier=" not in output or "TeamIdentifier=not set" in output:
            return False
        return _codesign_verify(codesign, app, check=False).returncode == 0
    except Exception:
        return False


def _desktop_macos_local_codesign(app: Path, *, desktop_dir: Path, identity: str = "-") -> bool:
    """Sign a local build inside-out (Mach-O files, nested frameworks/helpers, main bundle) with the
    repo's entitlements and an identifier-pinned DR when ad-hoc — a plain ``--deep --sign -`` gives
    a cdhash-only DR (TCC re-prompts every rebuild) and strips the JIT/mic entitlements.
    Raises on signing failure; True after strict verification."""
    codesign = shutil.which("codesign")
    if not codesign:
        return False

    ent_main = desktop_dir / "electron" / "entitlements.mac.plist"
    ent_inherit = desktop_dir / "electron" / "entitlements.mac.inherit.plist"
    if not (ent_main.exists() and ent_inherit.exists()):
        # Hardened-runtime restrictions apply to ad-hoc signatures too; signing
        # with --options runtime but WITHOUT allow-jit would leave Electron/V8
        # crashing on launch. Bail so the caller falls back to the legacy sign.
        raise FileNotFoundError(f"desktop entitlement plists missing under {desktop_dir / 'electron'}")

    def sign_path(
        path: Path, *, entitlements: Optional[Path] = None, identifier: Optional[str] = None,
        runtime: bool = True) -> None:
        args = [codesign, "--force", "--sign", identity, "--timestamp=none"]
        if runtime:
            args += ["--options", "runtime"]
        if entitlements is not None and entitlements.exists():
            args += ["--entitlements", str(entitlements)]
        if identifier and identity == "-":
            # Ad-hoc signatures get a cdhash-only DR by default; pin an
            # identifier-based DR so TCC has something stable to persist.
            args += ["--requirements", f'=designated => identifier "{identifier}"']
        args.append(str(path))
        subprocess.run(args, check=True, capture_output=True)

    # 1) Standalone Mach-O files (native modules, dylibs, crashpad handler),
    #    compared relative to the app root — the absolute path always contains
    #    the outer Hermes.app component.
    contents = app / "Contents"
    standalone: list[Path] = []
    for root, _dirs, files in os.walk(contents):
        root_path = Path(root)
        if any(part.endswith(".app") for part in root_path.relative_to(app).parts):
            continue  # nested helper apps are signed as bundles below
        for name in files:
            fp = root_path / name
            if name in {"chrome_crashpad_handler", "spawn-helper"} or fp.suffix in {".node", ".dylib"}:
                standalone.append(fp)
    for fp in sorted(standalone, key=lambda p: len(p.parts), reverse=True):
        sign_path(fp, runtime=False)

    # 2) Nested frameworks and helper apps, deepest first.
    bundles: set[Path] = set()
    frameworks_dir = contents / "Frameworks"
    if frameworks_dir.exists():
        for root, _dirs, _files in os.walk(frameworks_dir):
            p = Path(root)
            if p.suffix in {".framework", ".app"}:
                bundles.add(p)
    for bundle in sorted(bundles, key=lambda p: len(p.parts), reverse=True):
        # Every nested bundle takes the inherit plist, frameworks included: under the hardened
        # runtime Electron Framework needs allow-jit in its own signature, and signing it with
        # no entitlements strips what electron-builder's afterSign step applies in a real build.
        sign_path(bundle, entitlements=ent_inherit, identifier=_desktop_macos_bundle_id(bundle))

    # 3) The main bundle, with the app's own entitlements.
    sign_path(app, entitlements=ent_main, identifier=_desktop_macos_bundle_id(app))
    _codesign_verify(codesign, app, check=True)
    return True


def _macos_legacy_adhoc_resign(codesign: str, app: Path) -> bool:
    """Legacy deep ad-hoc re-sign; NEVER deletes the safeStorage keychain item (that would orphan every
    credential under it, and there is no verified successor identity here — the "Always Allow"
    prompt is recoverable, deletion is not)."""
    try:
        result = subprocess.run(
            [codesign, "--force", "--deep", "--sign", "-", str(app)], check=False, capture_output=True, text=True, encoding="utf-8", errors="replace"
        )
        if result.returncode != 0:
            print(
                f"  (warning: legacy ad-hoc re-sign failed (exit {result.returncode}); "
                "leaving safeStorage keychain item untouched)"
            )
            return False
        if _codesign_verify(codesign, app, check=False, text=True, encoding="utf-8", errors="replace").returncode != 0:
            print(
                "  (warning: legacy ad-hoc re-sign did not pass strict verification; "
                "leaving safeStorage keychain item untouched)"
            )
            return False
        print("  → macOS desktop re-signed (legacy ad-hoc); safeStorage keychain item left untouched")
        return True
    except Exception as exc:
        print(f"  (warning: macOS relaunch fixup skipped: {exc})")
    return False


def _desktop_macos_relaunchable_fixup(
    desktop_dir: Path, *, publisher_signing_configured: Optional[bool] = None,
    release_dir: Optional[Path] = None) -> bool:
    """Re-sign a locally-built macOS app so in-place self-update doesn't reset TCC grants.

    A rebuilt ad-hoc bundle (new cdhash, no stable Designated Requirement) reports
    "Hermes is damaged" and loses every grant. Clear quarantine xattrs, then sign
    with ``desktop.macos_signing_identity`` or identifier-pinned ad-hoc, keeping
    entitlements. When a configured identity fails (#121857): over a locally-signed
    install, retry identifier-pinned ad-hoc before the cdhash-only legacy sign;
    over a publisher-signed (Team ID) install, refuse — the weaker signature would
    orphan the keychain ACLs and TCC grants the update was asked to preserve
    (#123748). No-op with a publisher identity (CSC_LINK / APPLE_SIGNING_IDENTITY;
    callers may pass the decision so a later dotenv load can't reverse it) or an
    intact Developer ID signature. ``release_dir`` signs the STAGED bundle before
    promotion. Never raises.
    """
    if sys.platform != "darwin":
        return True
    if publisher_signing_configured is None:
        publisher_signing_configured = bool(
            os.environ.get("CSC_LINK") or os.environ.get("APPLE_SIGNING_IDENTITY"))
    if publisher_signing_configured:
        return True
    # ``release_dir`` (stage-and-swap, #86443): sign the STAGED bundle before it is promoted, so the live
    # app is never touched mid-sign.
    exe = _desktop_packaged_executable_in(release_dir or (desktop_dir / "release"))
    if exe is None:
        return True
    # exe = .../Hermes.app/Contents/MacOS/Hermes  ->  app bundle = .../Hermes.app
    app = exe.parents[2]
    if not str(app).endswith(".app") or not app.is_dir():
        return True
    codesign = shutil.which("codesign")
    if not codesign:
        return False
    if _desktop_macos_has_valid_real_signature(app):
        return True
    subprocess.run(["xattr", "-cr", str(app)], check=False)
    configured = _desktop_macos_local_signing_identity()
    identity = configured or "-"
    # The existing bundle this build's new signature replaces: the live release bundle the
    # staged pack is promoted over (``_swap_staged_desktop_app`` swaps by the same root
    # name), or the bundle being re-signed in place when no staging is involved. Its signing
    # class decides the fallback policy below; None when this is the first build.
    if release_dir is None:
        replaces = app
    else:
        try:
            replaces = desktop_dir / "release" / exe.relative_to(release_dir)
        except ValueError:
            replaces = None
        if not str(replaces).endswith(".app") or not replaces.is_dir():
            replaces = None
    try:
        if _desktop_macos_local_codesign(app, desktop_dir=desktop_dir, identity=identity):
            label = "keychain identity" if configured else "stable ad-hoc identity"
            print(f"  → macOS desktop signed with {label}; TCC grants persist across rebuilds")
            return True
    except Exception as exc:
        if configured:
            target_sig = _macos_signature_summary(codesign, replaces) if replaces else None
            if target_sig and target_sig["team"]:
                # #123748: a publisher-signed (Team ID) install must never be degraded to a
                # locally signed or ad-hoc build — the weaker signature changes the anchor
                # the keychain ACLs and TCC grants are bound against, orphaning safeStorage
                # credentials. Keep the existing bundle and name the remedy.
                print(
                    f"  ✗ macOS signing identity {configured!r} did not produce a verified "
                    f"signature, and the installed app is publisher-signed (Team ID "
                    f"{target_sig['team']}); keeping it (no ad-hoc fallback). Fix the identity "
                    "(desktop.macos_signing_identity in config.yaml) and update again."
                )
                return False
            # A configured cert can fail while the login keychain is locked (an SSH
            # update, #121857). For a locally-signed install, identifier-pinned ad-hoc
            # still keeps the designated requirement and entitlements — TCC re-prompts
            # once — where the cdhash-only ``--deep --sign -`` would reset every grant
            # on each rebuild.
            print(
                f"  (warning: configured macOS signing identity failed: {identity!r} ({exc}); "
                "falling back to identifier-pinned ad-hoc — TCC grants may need one "
                "re-prompt; run the update from the logged-in session to keep the "
                "certificate anchor)"
            )
            try:
                if _desktop_macos_local_codesign(app, desktop_dir=desktop_dir, identity="-"):
                    print(
                        "  → macOS desktop signed with stable ad-hoc identity; "
                        "TCC grants persist across rebuilds"
                    )
                    return True
            except Exception as adhoc_exc:
                exc = adhoc_exc
        print(f"  (warning: stable macOS signing failed ({exc}); using legacy ad-hoc sign)")
    return _macos_legacy_adhoc_resign(codesign, app)


def _app_asar_hash(app_path: Path) -> str | None:
    """Return the SHA-256 hex digest of an app bundle's app.asar, or None."""
    asar = app_path / "Contents" / "Resources" / "app.asar"
    if not asar.is_file():
        return None
    h = hashlib.sha256()
    try:
        with open(asar, "rb") as f:
            for chunk in iter(lambda: f.read(65536), b""):
                h.update(chunk)
        return h.hexdigest()
    except OSError:
        return None


def _swap_in_new_macos_bundle(tmp: Path, target: Path, old: Path) -> None:
    """Move a staged macOS bundle into place without losing the old bundle."""
    moved_old = False
    if target.exists():
        try:
            target.rename(old)
        except OSError:
            shutil.rmtree(tmp, ignore_errors=True)
            raise
        moved_old = True

    try:
        tmp.rename(target)
    except OSError as install_error:
        rollback_error: OSError | None = None
        if moved_old:
            try:
                old.rename(target)
            except OSError as exc:
                rollback_error = exc
        shutil.rmtree(tmp, ignore_errors=True)
        if rollback_error is not None:
            raise OSError(
                f"installing the staged bundle failed and rollback remains at {old}: "
                f"{rollback_error}"
            ) from install_error
        raise

    shutil.rmtree(old, ignore_errors=True)


def _running_macos_app_bundles() -> set[Path]:
    """``.app`` bundles of every live Hermes Desktop process. A running bundle is never swapped
    under: Electron loads ``app.asar`` chunks and helper apps lazily, so renaming its bundle away
    and deleting the old tree crashes the live app (the detached updater waits for it to exit)."""
    import psutil
    bundles: set[Path] = set()
    for proc in psutil.process_iter(["exe"]):
        exe = proc.info.get("exe") or ""
        if exe.endswith("/Contents/MacOS/Hermes"):
            bundles.add(Path(exe).resolve().parents[2])
    return bundles


def _stage_macos_bundle_copy(src: Path, dst: Path) -> None:
    """``ditto`` copies a bundle with its signature, xattrs and symlinks intact (``shutil`` drops
    the resource-fork metadata codesign verifies)."""
    subprocess.run(["/usr/bin/ditto", str(src), str(dst)], check=True, capture_output=True)


def _install_rebuilt_desktop_app(desktop_dir: Path, candidates: list[Path]) -> tuple[list[Path], list[str]]:
    """Copy the rebuilt macOS bundle into every stale or missing installed ``Hermes.app`` in
    *candidates* (``_installed_desktop_apps()``) (#52339).

    ``hermes desktop --build-only`` (what ``hermes update`` runs) packages into
    ``apps/desktop/release/`` only. Finder, the Dock and Spotlight launch the copy in
    ``/Applications`` (or ``~/Applications``), so without this step every update leaves the
    installed shell one build behind the backend it boots. The detached Desktop updater swaps
    only the bundle it was launched from, so an app running from ``release/`` never refreshed
    the installed copy either.

    Returns ``(installed, problems)``: bundles that were (re)installed, and one user-facing line per
    bundle that could not be (running, copy or swap failure). Both empty means every installed
    copy was already current.
    """
    if sys.platform != "darwin":
        return [], []
    rebuilt_exe = _desktop_packaged_executable(desktop_dir)
    if rebuilt_exe is None:
        return [], []
    # .../Hermes.app/Contents/MacOS/Hermes -> .../Hermes.app
    return _install_rebuilt_macos_bundles(
        rebuilt_exe.parents[2], candidates, running=_running_macos_app_bundles())


def _refresh_installed_desktop_apps(desktop_dir: Path) -> None:
    """Install the rebuilt bundle over stale or missing installed copies, report each outcome, and
    record which copies this update keeps current."""
    if not _owns_installed_desktop_apps():
        return
    owned = _installed_desktop_apps()
    missing = {app for app in owned if not app.exists()}
    installed, problems = _install_rebuilt_desktop_app(desktop_dir, owned)
    for app in installed:
        if app in missing:
            print(f"  ✓ Reinstalled the Desktop app at {app}: it had been removed, so Finder, "
                  "the Dock and Spotlight could not find Hermes")
        else:
            print(f"  ✓ Installed the rebuilt Desktop app at {app}")
    for problem in problems:
        print(f"  ⚠ {problem}")
    from hermes_cli.gui_uninstall import desktop_install_record
    from utils import atomic_json_write, read_json_or_empty
    # A copy that failed to reinstall stays recorded, so the next update retries it. Every
    # `hermes desktop` launch lands here: write only when the set changed.
    apps = [str(app) for app in owned]
    if read_json_or_empty(desktop_install_record()).get("apps", []) == apps:
        return
    try:
        atomic_json_write(desktop_install_record(), {"apps": apps})
    except OSError as exc:
        print(f"  ⚠ Could not record the installed Desktop app ({exc})")


def _update_owned_macos_bundles(candidates: list[Path]) -> list[Path]:
    """The existing bundles in *candidates* that only ``hermes update`` keeps current (#52339).

    Ownership comes from the bundle's own ``install-stamp.json``. ``updateMechanism: self`` is a
    bootstrap build (a local pack or the bootstrap download), and stamps older than the field
    predate every self-updating kind. Bundled/light releases update themselves and commit builds
    are external, so a local build must never be copied over them. No readable stamp, no claim.
    """
    owned = []
    for app in candidates:
        try:
            stamp = json.loads((app / "Contents" / "Resources" / "install-stamp.json").read_text(encoding="utf-8-sig"))
        except (OSError, ValueError):
            continue
        if isinstance(stamp, dict) and stamp.get("updateMechanism", "self") == "self":
            owned.append(app)
    return owned


def _owns_installed_desktop_apps() -> bool:
    """A packaged app runs the checkout under the default Hermes home, so only that checkout (on
    macOS) may build for it: a bundle from any other tree (a dev worktree) would split shell from
    backend."""
    if sys.platform != "darwin":
        return False
    from hermes_cli.main import PROJECT_ROOT
    from hermes_constants import get_default_hermes_root
    return Path(PROJECT_ROOT).resolve() == (get_default_hermes_root() / "hermes-agent").resolve()


def _installed_desktop_apps() -> list[Path]:
    """Installed macOS ``Hermes.app`` bundles this checkout's update owns.

    When no owned copy is left, a recorded one that has gone missing still counts: its ownership
    stamp left with the bundle, and without the record nothing would ever put it back (Finder, the
    Dock and Spotlight lose Hermes for good). A copy moved to the other Applications folder keeps
    its stamp, so it is found instead of doubled. Hermes' GUI uninstall deletes the record.
    """
    if not _owns_installed_desktop_apps():
        return []
    from hermes_cli.gui_uninstall import desktop_install_record, packaged_gui_app_paths
    from utils import read_json_or_empty
    candidates = packaged_gui_app_paths()
    if owned := _update_owned_macos_bundles(candidates):
        return owned
    recorded = read_json_or_empty(desktop_install_record()).get("apps")
    if not isinstance(recorded, list):
        return []
    return [app for app in candidates if str(app) in recorded and not app.exists()]


def _install_rebuilt_macos_bundles(
        rebuilt_app: Path, candidates: list[Path], *, running: set[Path]) -> tuple[list[Path], list[str]]:
    """Stage-and-swap ``rebuilt_app`` into each bundle path in ``candidates`` that is missing or
    whose ``app.asar`` differs. The rebuilt bundle already carries the stable local signing identity and no
    quarantine xattr (``_desktop_macos_relaunchable_fixup``); ``ditto`` preserves both, so nothing
    is re-signed here and TCC grants survive. A publisher-signed (Team ID) installation is never
    replaced by a locally signed build or a different signing/bundle identity — the swap is
    refused and reported instead (#123748)."""
    rebuilt_hash = _app_asar_hash(rebuilt_app)
    if rebuilt_hash is None:
        return [], []
    codesign = shutil.which("codesign")
    rebuilt_sig = _macos_signature_summary(codesign, rebuilt_app) if codesign else None
    installed: list[Path] = []
    problems: list[str] = []
    for app in candidates:
        # A swapper (this one, or an older hand-off that used ``.old``) may have died
        # between its renames; recover before judging what is installed.
        _recover_interrupted_swap(app, app.parent / f"{app.name}.hermes-update-old")
        _recover_interrupted_swap(app, app.parent / f"{app.name}.old")
        if app.is_dir() and _app_asar_hash(app) == rebuilt_hash:
            continue
        if app.resolve() in running:
            problems.append(
                f"{app} is running and was not refreshed; quit Hermes Desktop and run "
                "`hermes update` again (or update from inside the app)")
            continue
        if codesign:
            installed_sig = _macos_signature_summary(codesign, app)
            if installed_sig is not None:
                downgrade = _macos_signing_downgrade_error(installed_sig, rebuilt_sig)
                if downgrade:
                    problems.append(f"{app} not refreshed: {downgrade}")
                    continue
        tmp = app.parent / f"{app.name}.hermes-update-new"
        old = app.parent / f"{app.name}.hermes-update-old"
        shutil.rmtree(tmp, ignore_errors=True)
        try:
            _stage_macos_bundle_copy(rebuilt_app, tmp)
            _swap_in_new_macos_bundle(tmp, app, old)
        except (OSError, subprocess.CalledProcessError) as exc:
            shutil.rmtree(tmp, ignore_errors=True)
            kept = "; the previous app was kept" if app.exists() else ""
            problems.append(f"{app} could not be installed ({exc}){kept}")
            continue
        installed.append(app)
    return installed, problems


def _force_adhoc_macos_signing(env: dict, *, source_mode: bool) -> bool:
    """Force ad-hoc signing for the local packaged rebuild: with ``CSC_IDENTITY_AUTO_DISCOVERY`` on,
    electron-builder grabs any personal keychain cert and stalls the sign step or clobbers a
    notarized signature. No-op for source runs, off-macOS, with a real identity, or when pinned."""
    if sys.platform != "darwin" or source_mode:
        return False
    if env.get("CSC_LINK") or env.get("APPLE_SIGNING_IDENTITY") or "CSC_IDENTITY_AUTO_DISCOVERY" in env:
        return False
    env["CSC_IDENTITY_AUTO_DISCOVERY"] = "false"
    return True


def _promote_staged_desktop_app(desktop_dir: Path, staging_dir: Path) -> Path:
    """Sign and verify before swapping."""
    staged_executable = _desktop_packaged_executable_in(staging_dir)
    # Locally-built apps are ad-hoc signed; make them relaunchable after an
    # in-place self-update. Signs the STAGED bundle so the live app is never
    # half-signed. No-op on non-macOS and on real-identity builds.
    if not _desktop_macos_relaunchable_fixup(desktop_dir, release_dir=staging_dir):
        # #123748: the fixup refused to sign (configured identity failed, codesign
        # missing). Promoting would replace the live app with a bundle whose
        # signature was never established — fold the refusal into the same
        # previous-app-kept error path a missing build uses.
        _discard_desktop_staging(staging_dir)
        print("✗ The rebuilt desktop app could not be signed with a stable identity; "
              "not promoting it.")
        raise RuntimeError(f"Desktop signing refused the staged build. {_PREVIOUS_APP_KEPT}")

    # Validate only staging. The swap owns live-app rollback; raw in-place
    # pack backups are not part of this transaction.
    if staged_executable is None:
        _discard_desktop_staging(staging_dir)
        print(f"✗ Desktop build produced no launchable app in {staging_dir}")
        raise RuntimeError(f"Desktop build produced no launchable app. {_PREVIOUS_APP_KEPT}")
    held_by: list = []
    packaged_executable = _swap_staged_desktop_app(desktop_dir, staging_dir, held_by=held_by)
    if packaged_executable is None and held_by:
        from hermes_cli.desktop_release_holders import describe_block, holder_names
        print(describe_block(held_by, desktop_dir / "release"))
        raise RuntimeError(
            f"Could not publish the desktop build: {holder_names(held_by)} is using its folder. {_PREVIOUS_APP_KEPT}")
    if packaged_executable is None:
        print(f"✗ Could not install the rebuilt desktop app into {desktop_dir / 'release'}")
        raise RuntimeError(f"Could not publish the desktop build. {_PREVIOUS_APP_KEPT}")
    return packaged_executable


def _diagnose_esbuild_ignore_scripts(output: Optional[str]) -> None:
    """Print an actionable hint when a desktop build failed because esbuild's platform
    binary was never staged (`ignore-scripts=true` skips esbuild's postinstall, so the
    ``@esbuild/<platform>`` optional dependency is absent) — #53082. Best-effort: only
    adds context, never masks the original error."""
    text = output or ""
    if not ("@esbuild/" in text and "could not be found" in text) and "ignore-scripts" not in text:
        return
    print("  ⚠ This looks like esbuild's native binary is missing — commonly caused by")
    print("    `ignore-scripts=true` in your npm config, which skips esbuild's postinstall")
    print("    that stages the @esbuild/<platform> package.")
    print("    Fix: run `npm config get ignore-scripts` — if true, either set it to false")
    print("    (`npm config set ignore-scripts false`), then reinstall: `npm ci` in the repo root,")
    print("    or stage the binary directly: `node node_modules/esbuild/install.js` in apps/desktop.")


def build_prepared_desktop(desktop_dir: Path, *, source_mode: bool, npm: str, env: dict,
                           icons: Path | None = None) -> Optional[Path]:
    """Build prepared desktop sources, then publish the verified staged app."""
    from hermes_cli.source_build import run_in_custody  # npm writes the checkout: update custody

    if not source_mode and sys.platform == "win32" and (ancestor := _desktop_ancestor_in(desktop_dir)):
        # The Desktop running this build holds the exe lock the promotion rename needs,
        # and stopping it would kill this process first (#123499). Packing would only
        # produce a build that cannot be installed; leave the app as it is. Its content
        # stamp stays stale, so `hermes desktop` run outside the app rebuilds it
        # (_desktop_build_needed), and the in-app update completes with desktop=True.
        print(f"  ⚠ Skipped rebuilding the desktop app: this update is running inside it (pid {ancestor}),")
        print("    and Windows locks a running app's files. Quit Hermes Desktop and run `hermes desktop`")
        print("    from a terminal, or use Update now in Settings → About, to rebuild and reopen it.")
        return None
    build_label = "source build" if source_mode else "packaged app"
    build_env = dict(env)
    if sys.platform == "win32":
        # The installer stages pinned Git in its own PowerShell process. Product
        # builds run later, often with every system git removed from PATH; the
        # desktop stamp must still resolve this checkout's real HEAD.
        import pm
        build_env = pm.ensure("git", base_env=build_env).env
    if _force_adhoc_macos_signing(build_env, source_mode=source_mode):
        print("  → No Developer ID configured; ad-hoc signing this local rebuild "
              "(CSC_IDENTITY_AUTO_DISCOVERY=false)")
    build_args = ["--icons", str(icons)] if icons else []
    build_cmd = [npm, "run", "build", "--", *build_args]
    staging_dir = None if source_mode else _desktop_staging_dir(desktop_dir)
    if staging_dir is not None:
        # electron-builder packs in place; only the verified staging tree may
        # replace the running app, never a failed or incomplete build.

        stopped = _stop_desktop_processes_locking_build(desktop_dir)
        if stopped:
            print(f"  ⚠ Stopped running desktop app to free the build output (pid {', '.join(map(str, stopped))})")
    try:
        run_in_custody(desktop_dir.parents[1], build_cmd, f"Building desktop {build_label}", cwd=desktop_dir, env=build_env)
        if staging_dir is not None:
            from hermes_cli.update_stage import publish_stage

            publish_stage("Packaging the desktop app")
            run_in_custody(desktop_dir.parents[1], [npm, "run", "builder", "--", "--dir", "--publish", "never",
                           f"-c.directories.output={staging_dir}"], "Packaging the desktop app",
                           cwd=desktop_dir, env=build_env)
        packaged_executable = (
            _promote_staged_desktop_app(desktop_dir, staging_dir) if staging_dir is not None else None
        )
        return packaged_executable
    except subprocess.CalledProcessError as exc:
        _diagnose_esbuild_ignore_scripts(exc.output)
        raise
    finally:
        if staging_dir is not None:
            _discard_desktop_staging(staging_dir)
