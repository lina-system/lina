"""Tests for the Windows / Git Bash MSYS-path normalization in
``LocalEnvironment``.

Background
----------
On Windows, ``pwd -P`` inside Git Bash emits paths like
``/c/Users/NVIDIA``. ``subprocess.Popen(..., cwd=...)`` only accepts
native Windows paths (``C:\\Users\\NVIDIA``), and the validation done
by ``_resolve_safe_cwd`` was also checking the MSYS form against
``os.path.isdir``, which returns ``False`` on Windows. The combined
effect was a warning logged on every single terminal call:

    LocalEnvironment cwd '/c/Users/NVIDIA' is missing on disk;
    falling back to '/' so terminal commands keep working.
"""

import os

import pytest

from tools.environments import local as local_mod
from tools.environments.local import (
    _git_bash_bin_dirs,
    _make_run_env,
    _msys_to_windows_path,
    _windows_to_msys_path,
)


# ---------------------------------------------------------------------------
# _msys_to_windows_path — pure-function unit tests
# ---------------------------------------------------------------------------

class TestMsysToWindowsPath:
    @pytest.mark.platforms("linux")
    def test_noop_on_non_windows(self):
        # On a non-Windows host the function must never rewrite the path
        # — POSIX-style paths are real paths there.
        assert _msys_to_windows_path("/c/Users/NVIDIA") == "/c/Users/NVIDIA"
        assert _msys_to_windows_path("/home/teknium") == "/home/teknium"


# ---------------------------------------------------------------------------
# _windows_to_msys_path — reverse translation for bash builtin cd
# ---------------------------------------------------------------------------

class TestWindowsToMsysPath:
    @pytest.mark.platforms("linux")
    def test_noop_on_non_windows(self):
        assert _windows_to_msys_path(r"C:\Users\NVIDIA") == r"C:\Users\NVIDIA"


# ---------------------------------------------------------------------------
# Git Bash coreutils on PATH — non-login ``bash -c`` fallback (empty
# write_file error / terminal exit 127 when login bash is broken)
# ---------------------------------------------------------------------------

class TestGitBashCoreutilsOnPath:
    @pytest.mark.platforms("linux")
    def test_empty_off_windows(self, monkeypatch):
        monkeypatch.setattr(local_mod, "_git_bash_bin_dirs_cache", None)
        assert _git_bash_bin_dirs() == []

    @pytest.mark.platforms("linux")
    def test_make_run_env_noop_on_posix(self, monkeypatch):
        monkeypatch.setattr(local_mod, "_git_bash_bin_dirs_cache", None)
        run_env = _make_run_env({"PATH": "/usr/bin:/bin"})
        # No Windows git dirs injected on POSIX.
        assert "mingw64" not in run_env["PATH"]


def test_git_bash_dirs_stay_first_when_hermes_tools_move_behind_the_users(monkeypatch):
    """Git Bash's coreutils are store dirs too, but bash must find them before System32's."""
    import pm.install
    from tools.environments import local as local_mod

    bash_dir, node_dir, system32 = "/store/git/usr/bin", "/store/node", "/windows/system32"
    monkeypatch.setattr(pm.install, "_store_path_dirs", lambda: [bash_dir, node_dir])
    monkeypatch.setattr(local_mod, "_git_bash_bin_dirs", lambda: [bash_dir])
    path = os.pathsep.join([bash_dir, node_dir, system32])
    assert local_mod._user_tools_first(path).split(os.pathsep) == [bash_dir, system32, node_dir]
