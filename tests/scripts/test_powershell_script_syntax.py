"""The repo's PowerShell scripts stay discoverable and loadable as fetched strings."""

from __future__ import annotations

from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent.parent

# Every PowerShell script a user or CI machine actually runs. Discovered,
# not hardcoded: a new script in scripts/ gets gated automatically.
PS1_SCRIPTS = sorted(
    list(REPO_ROOT.glob("scripts/*.ps1"))
    + list(REPO_ROOT.glob("tests/install/*.ps1"))
    + list(REPO_ROOT.glob("*.ps1"))  # repo-root scripts (setup-hermes.ps1, activate.ps1)
)


# Scripts users fetch and run as a string, never from disk:
# `& ([scriptblock]::Create((irm <raw url>)))` (website/docs/user-guide/
# windows-native.md, scripts/update-test/HANDOFF.md). Windows PowerShell
# 5.1's irm keeps a UTF-8 BOM as a literal U+FEFF, so `param(` is no longer
# the first statement and the script dies with "The assignment expression is
# not valid". The BOM has been stripped twice and re-added once.
# (The GUI bootstrap adds a BOM to its *cached* copy on purpose, because it
# runs that copy with -File; see install_script.rs::prepare_cached_script_bytes.)
FETCHED_AS_STRING = (
    REPO_ROOT / "scripts/install.ps1",
    REPO_ROOT / "scripts/update-test/hermes-update-rehearsal.ps1",
)


@pytest.mark.parametrize("script", FETCHED_AS_STRING, ids=lambda p: p.name)
def test_fetched_scripts_have_no_utf8_bom(script: Path) -> None:
    assert not script.read_bytes().startswith(b"\xef\xbb\xbf"), (
        f"{script.relative_to(REPO_ROOT)} starts with a UTF-8 BOM; "
        "[scriptblock]::Create((irm ...)) cannot parse it on PowerShell 5.1"
    )


def test_repo_has_powershell_scripts_to_gate() -> None:
    """The glob must keep finding the scripts this gate exists for."""
    names = {p.name for p in PS1_SCRIPTS}
    assert "install.ps1" in names, PS1_SCRIPTS
