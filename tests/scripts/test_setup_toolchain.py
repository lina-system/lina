"""The CI bootstrap reads PM's pins without importing installed dependencies."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys

import pytest

from pm.lock import Lockfile
from pm.paths import lockfile_path
from pm.store import current_target
from tests.pm._fixtures import build_worker, client, isolated_python


@pytest.mark.parametrize("test_environment", [False, True], ids=["runtime", "tests"])
def test_development_setup_keeps_test_groups_out_of_the_runtime(tmp_path, monkeypatch, test_environment, build_worker):
    from types import SimpleNamespace
    import shutil

    from scripts.ci import setup_toolchain
    from pm import lock_project
    from tests.pm._fixtures import _wheel

    monkeypatch.setattr(Path, "home", lambda: tmp_path / "home")
    core = tmp_path / "core"
    core.mkdir()
    wheels = tmp_path / "wheels"
    wheels.mkdir()
    _wheel(wheels, "test_only_dep", "1.0")
    _wheel(wheels, "dev_only_dep", "1.0")
    (core / "pyproject.toml").write_text(
        '[project]\nname="ci-test-environment"\nversion="1"\nrequires-python=">=3.11"\n'
        '[project.optional-dependencies]\nall=[]\n'
        '[dependency-groups]\ndev=["dev-only-dep==1.0"]\ntest=["test-only-dep==1.0"]\n'
        '[tool.uv]\npackage=false\nno-index=true\ndefault-groups=[]\n'
        f'find-links=[{json.dumps(wheels.as_posix())}]\n', encoding="utf-8",
    )
    lock_project(core, python=Path(sys.executable), offline=True, explicit=True)
    home = tmp_path / "ci-home"
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.setattr("pm.paths.repo_root", lambda: core)
    files = {name: tmp_path / name for name in ("GITHUB_ENV", "GITHUB_OUTPUT", "GITHUB_PATH")}
    for name, file in files.items():
        monkeypatch.setenv(name, str(file))

    setup_toolchain.dependencies(SimpleNamespace(extras=[], home=home, test_environment=test_environment))

    outputs = dict(line.split("=", 1) for line in files["GITHUB_OUTPUT"].read_text(encoding="utf-8").splitlines())
    result = subprocess.run(
        [outputs["python-path"], "-I", "-c", "import importlib.util; print(importlib.util.find_spec('test_only_dep') is not None)"],
        cwd=tmp_path, capture_output=True, text=True, timeout=30,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == str(test_environment)
    probe = subprocess.run(
        [outputs["python-path"], "-I", "-c",
         "import importlib.util; print(importlib.util.find_spec('dev_only_dep') is not None)"],
        cwd=tmp_path, capture_output=True, text=True, timeout=30,
        check=False,
    )
    assert probe.returncode == 0, probe.stderr
    assert probe.stdout.strip() == str(test_environment)
    assert Path(outputs["venv"]).is_relative_to(home)
    assert not (core / ".venv").exists()
    from pm.environments import runtime_facts_path
    assert runtime_facts_path(core).exists() != test_environment
    if not test_environment:
        from pm import build_environment

        bundle_python = build_environment(source=core, out=tmp_path / "bundle-env",
                                          all_extras=True, no_install_project=True, explicit=True)
        bundle = subprocess.run(
            [bundle_python, "-I", "-c",
             "import importlib.util; assert importlib.util.find_spec('dev_only_dep') is None; "
             "assert importlib.util.find_spec('test_only_dep') is None"],
            cwd=tmp_path, capture_output=True, text=True, timeout=30,
            check=False,
        )
        assert bundle.returncode == 0, bundle.stderr


@pytest.mark.parametrize("toolchain,names", [
    ("python", {"python", "uv"}),
    ("node", {"node", "npm"}),
    ("all", {"python", "uv", "node", "npm"}),
])
def test_stdlib_bootstrap_exports_the_pm_lock(toolchain, names, tmp_path):
    root = Path(__file__).resolve().parents[2]
    output = tmp_path / "output"
    envfile = tmp_path / "environment"
    home = tmp_path / "runner state"
    env = {**os.environ, "GITHUB_OUTPUT": str(output), "GITHUB_ENV": str(envfile)}
    result = subprocess.run(
        [sys.executable, "-S", str(root / "scripts/ci/setup_toolchain.py"),
         "prepare", "--toolchain", toolchain, "--home", str(home)],
        cwd=tmp_path, env=env, capture_output=True, text=True, encoding="utf-8", timeout=30,
        check=False,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    values = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8-sig").splitlines())
    lock = Lockfile(lockfile_path())
    assert json.loads(values["packages"]) == sorted(names)
    assert values["target"] == current_target()
    for name in names:
        expected = lock.version(name)
        assert values[f"{name}-version"] == (expected.partition("+")[0] if name == "python" else expected)
    exported = dict(line.split("=", 1) for line in envfile.read_text(encoding="utf-8-sig").splitlines())
    assert Path(exported["HERMES_HOME"]) == home
    assert Path(exported["HERMES_RUNTIME_DIR"]).is_relative_to(home)
    assert not Path(exported["HERMES_RUNTIME_DIR"]).exists(), "prepare must not provision before cache restore"


@pytest.mark.parametrize("extras", ['"dev"', '{}', '[1]', '["dev\\nHERMES_HOME=bad"]', '["--all"]'])
def test_invalid_extras_do_not_export_or_install(extras, tmp_path):
    root = Path(__file__).resolve().parents[2]
    output = tmp_path / "output"
    home = tmp_path / "state"
    result = subprocess.run(
        [sys.executable, "-S", str(root / "scripts/ci/setup_toolchain.py"), "prepare",
         "--home", str(home), "--extras", extras],
        cwd=tmp_path, env={**os.environ, "GITHUB_OUTPUT": str(output)},
        capture_output=True, text=True, encoding="utf-8", timeout=30,
        check=False,
    )
    assert result.returncode != 0
    assert "extras must be a JSON array of extra names" in result.stderr
    assert not output.exists()
    assert not home.exists()


_WHEEL = "https://github.com/KittenML/KittenTTS/releases/download/0.8.1/kittentts-0.8.1-py3-none-any.whl"
_DOWNLOAD_ERRORS = {
    "forbidden": (
        f"error: Failed to generate package metadata for `kittentts==0.8.1 @ direct+{_WHEEL}`\n"
        f"  Caused by: Failed to fetch: `{_WHEEL}`\n"
        f"  Caused by: HTTP status client error (403 Forbidden) for url ({_WHEEL})\n"
    ),
    "error-page-body": (
        f"error: Failed to generate package metadata for `kittentts==0.8.1 @ direct+{_WHEEL}`\n"
        f"  cause: Failed to read metadata: {_WHEEL}\n"
        "  cause: Failed to read from zip file\n"
        "  cause: Encountered an unexpected header (actual: 0x783f3c0a, expected: 0x4034b50).\n"
    ),
}
_PERMANENT_ERRORS = {
    "resolution": (
        "  x No solution found when resolving dependencies:\n"
        "  `-> Because only the following versions of foo are available and your project depends on foo>=9, "
        "we can conclude that your project's requirements are unsatisfiable.\n"
    ),
    "hash-mismatch": (
        "error: Failed to download `foo==1.0`\n"
        "  Caused by: Hash mismatch for `foo==1.0`\n"
        "Expected:\n  sha256:aaaa\nComputed:\n  sha256:bbbb\n"
    ),
}


class _FakeInstaller:
    def __init__(self, failures):
        self.failures = list(failures)
        self.calls = 0

    def __call__(self):
        from pm.package import InstallError

        self.calls += 1
        if self.failures:
            # The shape PM gives a failed uv run: its exit code and output tail.
            raise InstallError("venv", f"uv lock exited 2: {self.failures.pop(0)}")
        return "venv"


@pytest.fixture
def pauses(monkeypatch):
    from scripts.ci import setup_toolchain

    slept = []
    monkeypatch.setattr(setup_toolchain.time, "sleep", slept.append)
    return slept


@pytest.mark.parametrize("output", _DOWNLOAD_ERRORS.values(), ids=_DOWNLOAD_ERRORS)
def test_dependency_download_failures_are_retried_with_pauses(output, pauses):
    from scripts.ci.setup_toolchain import retry_downloads

    installer = _FakeInstaller([output, output])

    assert retry_downloads(installer) == "venv"
    assert installer.calls == 3
    assert len(pauses) == 2 and sum(pauses) >= 90


def test_a_download_that_keeps_failing_fails_with_the_last_error(pauses):
    from pm.package import InstallError
    from scripts.ci.setup_toolchain import retry_downloads

    last = _DOWNLOAD_ERRORS["error-page-body"]
    installer = _FakeInstaller([_DOWNLOAD_ERRORS["forbidden"]] * 2 + [last])

    with pytest.raises(InstallError, match="unexpected header"):
        retry_downloads(installer)
    assert installer.calls == 3


@pytest.mark.parametrize("output", _PERMANENT_ERRORS.values(), ids=_PERMANENT_ERRORS)
def test_failures_that_are_not_downloads_are_not_retried(output, pauses):
    from pm.package import InstallError
    from scripts.ci.setup_toolchain import retry_downloads

    installer = _FakeInstaller([output])

    with pytest.raises(InstallError):
        retry_downloads(installer)
    assert installer.calls == 1
    assert pauses == []
