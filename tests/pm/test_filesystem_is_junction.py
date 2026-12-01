"""is_junction answers for any path, including one that does not exist yet."""
from pathlib import Path

import pytest

from pm.filesystem import is_junction


@pytest.mark.platforms("any")
def test_missing_path_is_not_a_junction(tmp_path: Path) -> None:
    # A first plugin install probes plugins/<name> before anything is there.
    assert is_junction(tmp_path / "absent") is False
    assert is_junction(tmp_path / "absent" / "deeper") is False
    # POSIX stat results have no reparse tag at all.
    assert is_junction(tmp_path) is False
