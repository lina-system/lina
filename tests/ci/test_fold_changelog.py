"""scripts/release/fold_changelog.py: fragments land in their block of the release's section, in issue order."""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts" / "release"))

from fold_changelog import fold

CHANGELOG = """# Changelog

## [Unreleased]

## [0.0.1-alpha.1]

### Fixed

- Old fix (#1).

### Known issues

- A bug (#9).

## Before 0.0.1

Earlier.
"""


def test_fragments_join_their_block_and_a_missing_block_takes_its_place_in_order() -> None:
    out = fold(CHANGELOG, "0.0.1-alpha.1", ["### Fixed\n\n- New fix\n  that wraps (#2).\n", "### Changed\n\n- A change (#3).\n"])
    section = out[out.index("## [0.0.1-alpha.1]") : out.index("## Before")]
    assert section.index("### Changed") < section.index("- A change (#3).") < section.index("### Fixed")
    assert section.index("- Old fix (#1).") < section.index("- New fix\n  that wraps (#2).") < section.index("### Known issues")
    assert out.startswith("# Changelog\n\n## [Unreleased]\n") and out.endswith("## Before 0.0.1\n\nEarlier.\n")
