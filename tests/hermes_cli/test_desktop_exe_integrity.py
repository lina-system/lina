"""Behavior tests for the Windows desktop-exe integrity gate (#69179).

The desktop self-update chain (Desktop → hermes-setup --update →
``hermes update`` → ``hermes desktop --build-only`` → relaunch) rebuilds
Hermes.exe on the end user's machine. Before this gate, "build succeeded" was
just "the file exists", so a truncated PE (corrupt cached Electron zip), a
non-PE file, or a wrong-architecture tree shipped as the new app — Windows
then refuses to launch it with "This app can't run on your computer"
(此应用无法在你的电脑上运行) and the user has no working install left.

These tests exercise PE validation and rejection before publication.
"""

from __future__ import annotations

import struct
from pathlib import Path
from unittest.mock import patch

import pytest

from hermes_cli import main_desktop
from hermes_platform.host import facts

PE_AMD64 = 0x8664


@pytest.fixture(autouse=True)
def _clear_host_fact_caches():
    facts.clear_caches()
    yield
    facts.clear_caches()


def make_pe(path: Path, machine: int = PE_AMD64, *, truncate_to: int | None = None) -> Path:
    """Write a minimal, structurally-complete PE file with one section.

    Layout: DOS header (e_lfanew=0x80) → PE signature + COFF header at 0x80 →
    one 40-byte section entry whose raw data spans [0x200, 0x400). Total file
    size 0x400 unless ``truncate_to`` cuts it short (the corrupt-download
    shape).
    """
    buf = bytearray(0x400)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, 0x80)
    buf[0x80:0x84] = b"PE\x00\x00"
    # COFF: machine, nsections=1, timestamp, symtab ptr, nsyms, opt-hdr size=0, chars
    struct.pack_into("<HHIIIHH", buf, 0x84, machine, 1, 0, 0, 0, 0, 0x0002)
    # Section table entry at 0x80 + 24 = 0x98; SizeOfRawData @+16, PointerToRawData @+20
    section_off = 0x98
    struct.pack_into("<II", buf, section_off + 16, 0x200, 0x200)
    data = bytes(buf if truncate_to is None else buf[:truncate_to])
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


# ─── staged integrity gate ─────────────────────────────────────────────────


@pytest.mark.platforms("linux")
def test_corrupt_staged_app_keeps_live_bytes_without_backup_recovery(tmp_path, monkeypatch, capsys):
    """Exercise publication and PE parsing, not Windows host/architecture discovery."""
    desktop_dir = tmp_path / "apps" / "desktop"
    live_exe = desktop_dir / "release" / "linux-unpacked" / "hermes"
    make_pe(live_exe)
    live_bytes = live_exe.read_bytes()
    assert main_desktop._parse_pe_machine(live_exe) == PE_AMD64
    # The host-native layout makes discovery/swap real; PE is just fixture data.
    staging = main_desktop._desktop_staging_dir(desktop_dir)
    staged_exe = make_pe(staging / "linux-unpacked" / "hermes", truncate_to=0x300)
    staged_bytes = staged_exe.read_bytes()
    backup_exe = make_pe(staging / "linux-unpacked.bak" / "hermes")
    old_diagnostic = staging / "linux-unpacked.corrupt" / "diagnostic"
    old_diagnostic.parent.mkdir()
    old_diagnostic.write_bytes(b"previous diagnostic")
    # Raw in-place pack recovery material is not owned by this transaction.
    live_backup = make_pe(live_exe.parent.with_name("linux-unpacked.bak") / "hermes")

    checked = []

    def check_pe(path):
        checked.append(path)
        try:
            main_desktop._parse_pe_machine(path)
        except ValueError as exc:
            return str(exc)
        return None

    discard = main_desktop._discard_desktop_staging

    def check_before_discard(path):
        assert path == staging
        assert staged_exe.read_bytes() == staged_bytes
        assert backup_exe.read_bytes() == live_bytes
        assert old_diagnostic.read_bytes() == b"previous diagnostic"
        discard(path)

    monkeypatch.setattr(main_desktop, "_discard_desktop_staging", check_before_discard)
    with patch.object(main_desktop.os, "rename", wraps=main_desktop.os.rename) as rename:
        with pytest.raises(RuntimeError, match="previous desktop app was left untouched"):
            main_desktop._promote_staged_desktop_app(desktop_dir, staging, integrity_check=check_pe)
        rename.assert_not_called()

    assert checked == [staged_exe]
    assert live_exe.read_bytes() == live_bytes
    assert live_backup.read_bytes() == live_bytes
    assert not staging.exists()
    assert not list((desktop_dir / "release").glob("*.previous"))
    out = capsys.readouterr().out
    assert "integrity check" in out
    assert "truncated executable" in out
