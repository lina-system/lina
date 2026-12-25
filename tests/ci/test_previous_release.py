"""scripts/release/previous_release.sh: the release a build must upgrade from is the one just before it, not the newest."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release" / "previous_release.sh"
# As `gh release list` prints them: the newest first.
PUBLISHED = ["v0.2.0", "v0.1.0", "v0.1.0-alpha.10", "v0.1.0-alpha.2", "v0.1.0-alpha.1", "v0.0.1-alpha.1.1"]


def _previous(tag: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(SCRIPT), tag], input="\n".join(PUBLISHED) + "\n", capture_output=True, text=True, check=False
    )


@pytest.mark.parametrize(
    ("tag", "previous"),
    [
        ("v0.1.1", "v0.1.0"),
        ("v0.1.1-rc.1", "v0.1.0"),
        ("v0.2.0", "v0.1.0"),
        ("v0.3.0-dev.5500+0123456789", "v0.2.0"),
        ("v0.1.0", "v0.1.0-alpha.10"),
        ("v0.1.0-alpha.10", "v0.1.0-alpha.2"),
        ("v0.1.0-alpha.2.nightly.20261224", "v0.1.0-alpha.2"),
    ],
)
def test_a_build_upgrades_from_the_release_just_before_it(tag, previous):
    assert _previous(tag).stdout == f"{previous}\n"


def test_a_build_with_no_release_before_it_fails():
    result = _previous("v0.0.1-alpha.1")
    assert result.returncode == 1
    assert result.stdout == ""
