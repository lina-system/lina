"""Legacy pythonw launcher normalization.

``gateway_windows._resolve_detached_python`` normalizes a legacy
``pythonw.exe`` interpreter (pre-aa2ae36c3f launchers / argv snapshots)
to the sibling console ``python.exe`` so respawns use the hidden-console
design (#54220/#56747) and don't die with ``RuntimeError: sys.stderr is
None`` (#71671).

``_resolve_detached_python`` is a pure path helper and runs on any host.
"""

from __future__ import annotations

from pathlib import Path

from hermes_cli import gateway_windows

# ---------------------------------------------------------------------------
# _resolve_detached_python: legacy pythonw normalization
# ---------------------------------------------------------------------------

def _make_venv(tmp_path: Path, *, with_console_python: bool) -> tuple[Path, Path]:
    scripts = tmp_path / "venv" / "Scripts"
    scripts.mkdir(parents=True)
    pythonw = scripts / "pythonw.exe"
    pythonw.write_text("", encoding="utf-8")
    python = scripts / "python.exe"
    if with_console_python:
        python.write_text("", encoding="utf-8")
    return pythonw, python

def test_resolve_detached_python_swaps_legacy_pythonw_for_console_sibling(tmp_path):
    pythonw, python = _make_venv(tmp_path, with_console_python=True)

    exe, venv_dir, extra = gateway_windows._resolve_detached_python(str(pythonw))

    assert exe == str(python)
    assert venv_dir == tmp_path / "venv"
    assert extra == []

