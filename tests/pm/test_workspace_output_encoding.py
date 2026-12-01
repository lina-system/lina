"""Captured package-tool output must not depend on the host's ANSI code page."""

import locale
import os
from pathlib import Path
import subprocess
import sys

import pytest

import pm.workspace as ws
from pm.package import InstallError


@pytest.fixture
def legacy_locale_child(monkeypatch):
    # The canonical runner enables UTF-8 mode. Pin only subprocess's default
    # encoding seam to a legacy locale; keep the real host and pipe I/O.
    monkeypatch.setattr(locale, "getencoding", lambda: "cp1252")
    monkeypatch.setattr(subprocess, "_text_encoding", locale.getencoding)
    real_run = subprocess.run

    def run(*, stdout=b"", stderr=b"", returncode=0, **kwargs):
        script = (
            "import sys; "
            f"sys.stdout.buffer.write({stdout!r}); "
            f"sys.stderr.buffer.write({stderr!r}); "
            f"sys.exit({returncode})"
        )
        return real_run([sys.executable, "-c", script], **kwargs)

    return run


@pytest.mark.parametrize("stage", ["lock", "sync"])
@pytest.mark.parametrize("stream", ["stdout", "stderr"])
@pytest.mark.parametrize("suffix", [b"", b"\xff"], ids=["utf8", "invalid-byte"])
def test_uv_failure_retains_utf8_build_diagnostic(
    tmp_path, monkeypatch, legacy_locale_child, stage, stream, suffix
):
    diagnostic = "🔍 cryptography: OpenSSL headers not found"
    raw = diagnostic.encode("utf-8") + suffix + b"\n"
    expected = diagnostic + ("�" if suffix else "")
    core = tmp_path / "core"
    core.mkdir()
    (core / "pyproject.toml").write_text('[project]\nname="test-core"\nversion="1"\n')
    from pm.environment import PythonEnvironment

    environment = PythonEnvironment(
        uv=Path(sys.executable), python=Path(sys.executable),
        destination=tmp_path / "venv", cache=tmp_path / "cache", env=dict(os.environ),
    )
    completed = []

    def run_uv(cmd, **kwargs):
        # Successful lock output must also be decoded before sync can run.
        output = {stream: raw} if cmd[1] == stage else {"stdout": raw, "stderr": raw}
        result = legacy_locale_child(
            **output, returncode=17 if cmd[1] == stage else 0, **kwargs
        )
        completed.append(result)
        return result

    monkeypatch.setattr("pm.environment.subprocess.run", run_uv)
    with pytest.raises(InstallError) as excinfo:
        ws.lock_and_sync([], [], root=tmp_path / "workspace", source=core,
                         seed_lock=None, environment=environment)

    assert type(excinfo.value) is InstallError  # A build error is not a resolver conflict.
    assert excinfo.value.cause == f"uv {stage} exited 17: {expected}"
    assert getattr(completed[-1], stream) == expected + "\n"

