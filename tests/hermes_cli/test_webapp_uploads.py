from __future__ import annotations

from pathlib import Path
import re

import pytest

from hermes_cli import staged_uploads


@pytest.mark.parametrize(
    ("filename", "suffix"),
    [
        ("отчёт.docx", ".docx"),
        ("../../таблица.xlsx", ".xlsx"),
        (r"..\..\таблица.xlsx", ".xlsx"),
        ("!!!.PDF", ".PDF"),
        ("long-" * 100 + ".docx", ".docx"),
        ("report.tar.gz", ".gz"),
        ("x." + "a" * 200, None),
        ("../../..", ""),
        (None, ""),
    ],
    ids=["cyrillic", "traversal", "backslashes", "punctuation", "long-stem",
         "compound", "long-suffix", "dots", "missing"],
)
def test_safe_upload_filename_is_bounded_basename_with_document_suffix(filename, suffix):
    cleaned = staged_uploads._safe_filename(filename)
    assert 1 <= len(cleaned) <= 120
    assert re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9._-]*", cleaned)
    assert Path(cleaned).name == cleaned
    assert Path(cleaned).stem.strip(".-")
    if suffix is not None:
        assert Path(cleaned).suffix == suffix
