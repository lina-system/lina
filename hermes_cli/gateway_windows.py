"""What is left of the Windows gateway service backend: the frozen ``windowless_gateway_restart_spec``
an already-running ``hermes update`` imports, and the SCM ownership test behind
``hermes_cli.gateway.find_windows_gateway_services``.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path


def _hermes_home() -> Path:
    from hermes_cli.config import get_hermes_home

    return Path(get_hermes_home())


def hermes_service_roots() -> tuple[str, ...]:
    """Directories a Hermes-owned SCM service binary lives under: the checkout (its ``venv`` included),
    the running interpreter's ``Scripts`` dir (``hermes.exe`` shim) and the ``gateway-service`` launcher dir."""
    project_root = Path(__file__).resolve().parent.parent
    return (str(project_root), str(Path(sys.executable).parent), str(_hermes_home() / "gateway-service"))


def _normalize_windows_path(value: str) -> str:
    return value.strip().lstrip('"').replace("\\", "/").rstrip("/").casefold()


def hermes_owns_windows_service(name: str, binpath: str, hermes_roots: tuple[str, ...]) -> bool:
    """Positive ownership of an SCM service: LINA-named (``lina*``) or its binary path starts under a
    LINA root. Hermes Agent's ``Hermes*`` services on the same account are another product's, never
    LINA's by name. Pure so it is testable off-Windows. A Scheduled-Task-launched gateway descends from
    ``svchost.exe`` hosting ``Schedule``; without this gate the updater took Task Scheduler for the
    gateway's supervisor and ``sc.exe stop Schedule`` aborted every update (#97208)."""
    normalized_name = "".join(char for char in name.casefold() if char.isalnum())
    if normalized_name.startswith("lina"):
        return True
    candidate = _normalize_windows_path(binpath)
    return any(candidate.startswith(_normalize_windows_path(root) + "/") for root in hermes_roots if root)


def _stable_gateway_working_dir(project_root: Path) -> str:
    """Stable cwd for detached/startup runs: anchor at HERMES_HOME when it exists (mirrors the POSIX
    service invariant) so a moved checkout/worktree can't fail the ``cd`` step; else the checkout."""
    from hermes_cli.config import get_hermes_home

    try:
        home = get_hermes_home()
        if home and Path(home).is_dir():
            return str(Path(home))
    except Exception:
        pass
    return str(project_root)


def _resolve_detached_python(python_exe: str) -> tuple[str, Path, list[str]]:
    """Return (hidden_console_python, venv_dir, extra_pythonpath) for detached runs. ``extra_pythonpath``
    is always empty now; the tuple shape is kept so every call site stays unchanged.

    Returns the venv's **console** ``python.exe`` — deliberately NOT ``pythonw.exe``. Every detached launch
    path pairs this interpreter with a hidden-console mechanism (``CREATE_NO_WINDOW`` creationflags, or
    ``WScript.Shell.Run`` window style 0), so the daemon owns a single hidden console that all of its
    console-subsystem descendants (git, gh, cmd, node, wmic, powershell, …) inherit instead of each
    allocating a visible flashing one. A GUI-subsystem ``pythonw.exe`` daemon has NO console, which is what
    made every descendant spawn flash (#54220/#56747) and forced the endless per-call-site CREATE_NO_WINDOW
    sweep. Root cause isolated + A/B verified on Windows 11 by the desktop backend fix (commit aa2ae36c3f).
    - uv venv launcher: ``venv\\Scripts\\python.exe`` under ``CREATE_NO_WINDOW`` re-execs the base
    interpreter *windowless* — the child inherits the shim's hidden console, so no conhost flashes (the
    #52239 concern). The historical "CREATE_NO_WINDOW cannot suppress the second window" observations were
    made while ``DETACHED_PROCESS`` was in the flag bundle, where MSDN specifies CREATE_NO_WINDOW is IGNORED
    — the hide bit was dead, not ineffective. The base-interpreter + PYTHONPATH-overlay detour is therefore
    unnecessary; the venv shim resolves imports itself. - Console python restores stdout/stderr, so daemon
    logs flow normally.
    Legacy normalization: launchers and argv snapshots from pre-aa2ae36c3f installs lead with
    ``pythonw.exe``. When the sibling console ``python.exe`` exists, swap to it so respawns and regenerated
    launchers get the hidden-console design instead of resurrecting the console-less daemon (the
    #54220/#56747 flash class, plus the ``sys.stderr is None`` startup-crash class from #71671).
    """
    p = Path(python_exe)
    if p.name.lower() in ("pythonw.exe", "pythonw"):
        sibling = p.with_name("python.exe" if p.suffix else "python")
        try:
            if sibling.exists():
                p = sibling
                python_exe = str(sibling)
        except OSError:
            # Can't stat the sibling — keep the original interpreter: a console-less gateway is
            # worse than a hidden-console one, but a failed respawn is worse still.
            pass
    return (python_exe, p.parent.parent, [])


def _prepend_pythonpath(env_overlay: dict[str, str], entries: list[str]) -> None:
    clean_entries = [entry for entry in entries if entry]
    if not clean_entries:
        return
    existing = os.environ.get("PYTHONPATH", "")
    if existing:
        clean_entries.append(existing)
    env_overlay["PYTHONPATH"] = os.pathsep.join(clean_entries)


def windowless_gateway_restart_spec(run_argv: list[str], home: str | None = None) -> tuple[list[str], str, dict[str, str]]:
    """(argv, cwd, env overlay) for a hidden-console gateway respawn; arguments after the interpreter
    are preserved verbatim. Non-Windows or a non-python argv[0] → argv unchanged, empty overlay.

    The post-update restart paths build their respawn command from ``get_python_path()`` (the venv's console
    ``python.exe``). That is the right interpreter: the watcher launches it with ``CREATE_NO_WINDOW`` detach
    flags, so the respawned gateway owns a single hidden console that all of its descendants inherit —
    nothing flashes (#54220/#56747; the old pythonw.exe rewrite here produced a console-less gateway whose
    every console-subsystem child allocated a visible conhost). This helper now only normalizes the
    interpreter via ``_resolve_detached_python`` and supplies the stable cwd + env overlay (HERMES_HOME,
    VIRTUAL_ENV, PYTHONPATH) so the respawn doesn't depend on the watcher's transient working directory.
    ``HERMES_HOME`` is ``home`` when given: a replayed selectorless argv runs on whatever home its
    environment names, so the paused runtime's home, not the updater's, must come back.
    """
    if not run_argv or sys.platform != "win32":
        return run_argv, "", {}
    from hermes_cli.gateway import PROJECT_ROOT

    try:
        hidden_console_python, venv_dir, extra_pythonpath = _resolve_detached_python(run_argv[0])
    except Exception:
        return run_argv, "", {}

    try:
        hermes_home = str(Path(home or _hermes_home()).resolve())
    except Exception:
        hermes_home = ""
    env_overlay: dict[str, str] = {"PYTHONIOENCODING": "utf-8", "HERMES_GATEWAY_DETACHED": "1", "VIRTUAL_ENV": str(venv_dir)}
    if hermes_home:
        env_overlay["HERMES_HOME"] = hermes_home
    _prepend_pythonpath(env_overlay, [str(PROJECT_ROOT), *extra_pythonpath])
    return [hidden_console_python, *run_argv[1:]], _stable_gateway_working_dir(PROJECT_ROOT), env_overlay
