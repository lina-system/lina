"""The normal Lina install publishes a runnable lexical reader in its managed bin."""

import subprocess
from argparse import Namespace
from pathlib import Path

import pytest

from hermes_cli import doctor, helper_install, lina_services, store
from hermes_cli.subcommands.install import _cmd_install
from plugins.memory import import_provider_module


@pytest.mark.platforms("posix")
def test_lina_install_publishes_reader_in_managed_bin(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root = tmp_path / "lina"
    cargo = tmp_path / "cargo"
    cargo.write_text(
        """#!/bin/sh
set -eu
[ "$1" = install ]
shift
while [ "$#" -gt 0 ]; do
    case "$1" in
        --root) root=$2; shift ;;
        --path) crate=$2; shift ;;
        --target-dir) target=$2; shift ;;
    esac
    shift
done
[ "${crate##*/}" = lina-store-reader ]
mkdir -p "$target/release" "$root/bin"
printf '#!/bin/sh\\nprintf "[]\\\\n"\\n' > "$root/bin/lina-store-reader"
chmod 755 "$root/bin/lina-store-reader"
""",
        encoding="utf-8",
    )
    cargo.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tmp_path}:/usr/bin:/bin")
    monkeypatch.setenv("HERMES_HOME", str(root))
    monkeypatch.setattr(helper_install, "cmd_install", lambda _: 0)
    monkeypatch.setattr(store, "install_step", lambda: 0)
    monkeypatch.setattr(lina_services, "install_gateway_step", lambda *, services: 0)

    with pytest.raises(SystemExit) as result:
        _cmd_install(Namespace(shims=False, role=None, services=False))

    assert result.value.code == 0
    binary = root / "bin" / "lina-store-reader"
    assert binary.is_file()
    process = subprocess.run([binary, "serve"], capture_output=True, check=True, timeout=5)
    assert process.stdout == b"[]\n"
    assert not (root / "runtime" / "store-reader-target").exists()


@pytest.mark.platforms("posix")
def test_a_failed_reader_build_still_installs_store_and_says_how_to_retry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    root = tmp_path / "lina"
    cargo = tmp_path / "cargo"
    cargo.write_text(
        """#!/bin/sh
while [ "$#" -gt 0 ]; do
    [ "$1" = --target-dir ] && mkdir -p "$2/release"
    shift
done
exit 101
""",
        encoding="utf-8",
    )
    cargo.chmod(0o755)
    installed = tmp_path / "store-ready"

    def install_store() -> int:
        installed.touch()
        return 0

    monkeypatch.setenv("PATH", f"{tmp_path}:/usr/bin:/bin")
    monkeypatch.setenv("HERMES_HOME", str(root))
    monkeypatch.setattr(helper_install, "cmd_install", lambda _: 0)
    monkeypatch.setattr(store, "install_step", install_store)
    monkeypatch.setattr(lina_services, "install_gateway_step", lambda *, services: 0)

    with pytest.raises(SystemExit) as result:
        _cmd_install(Namespace(shims=False, role=None, services=False))

    assert result.value.code == 0
    assert installed.exists()
    assert "rerun `lina install` to retry" in capsys.readouterr().out
    assert not (root / "bin" / "lina-store-reader").exists()
    assert not (root / "runtime" / "store-reader-target").exists()


def test_lina_install_without_cargo_still_installs_store(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    installed = tmp_path / "store-ready"

    def install_store() -> int:
        installed.touch()
        return 0

    monkeypatch.setenv("PATH", str(tmp_path))
    monkeypatch.setattr(helper_install, "cmd_install", lambda _: 0)
    monkeypatch.setattr(store, "install_step", install_store)
    monkeypatch.setattr(lina_services, "install_gateway_step", lambda *, services: 0)

    with pytest.raises(SystemExit) as result:
        _cmd_install(Namespace(shims=False, role=None, services=False))

    assert result.value.code == 0
    assert installed.exists()
    assert "Cargo" in capsys.readouterr().out


@pytest.mark.platforms("posix")
def test_doctor_reports_the_managed_reader_selection_version_and_probe_reason(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from hermes_state_store import StoreUnavailableError

    binary = tmp_path / "bin" / "lina-store-reader"
    binary.parent.mkdir()
    binary.write_text("#!/bin/sh\nread -r request\nprintf '[]\\n'\n", encoding="utf-8")
    binary.chmod(0o755)
    (tmp_path / ".crates.toml").write_text(
        '[v1]\n"lina-store-reader 0.1.0 (path+file:///crate)" = ["lina-store-reader"]\n',
        encoding="utf-8",
    )
    (tmp_path / "config.yaml").write_text("memory:\n  store_reader: auto\n", encoding="utf-8")
    monkeypatch.setenv("PATH", str(tmp_path))
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))

    def no_store_dsn() -> str:
        raise StoreUnavailableError("no store configured for this test")

    reader = import_provider_module("lina-memory", "store_reader")
    monkeypatch.setattr("hermes_state_store.resolve_dsn", no_store_dsn)
    assert reader.resolve_binary() == str(binary)
    checks = tuple(row for row in doctor.DOCTOR_CHECKS if row[0] == "Memory Store Reader")
    monkeypatch.setattr(doctor, "DOCTOR_CHECKS", checks)

    doctor.run_doctor(Namespace(fix=False))

    output = capsys.readouterr().out
    assert "selected: rust" in output
    assert f"{binary} (version 0.1.0)" in output
    assert "the memory store connection is not configured" in output
