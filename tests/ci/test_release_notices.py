"""scripts/ci/check_ported_notices.py: every inherited source has a row, a notice and a place in a release."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "ci"))

import check_ported_notices as cpn

HEAD = "| " + " | ".join(cpn.COLUMNS) + " |\n|" + " --- |" * len(cpn.COLUMNS) + "\n"
ROW = "| Vendor | `vendor/` | example.org | MIT | `vendor/LICENSE` | None | `lina-server` | Keep. |\n"
OWN = "| Path | What |\n| --- | --- |\n| `LICENSE` | Own. |\n"
RELEASE = "LICENSE lina-server lina-agent-runtime\nvendor/LICENSE lina-server\n"


def _tree(root: Path, files: dict[str, str]) -> Path:
    base = {
        "LICENSE": "own\n",
        "vendor/LICENSE": "MIT\n",
        "vendor/code.rs": "// Vendored from example.org\n",
        "src/own.rs": "// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0\n",
        cpn.TABLE: HEAD + ROW + "\n" + OWN,
        cpn.RELEASE_LIST: RELEASE,
    }
    for name, text in {**base, **files}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for args in (["init", "-q"], ["add", "-A"]):
        subprocess.run(["git", *args], cwd=root, env=env, check=True, stdin=subprocess.DEVNULL, timeout=60)
    return root


def test_this_repository_has_a_row_and_a_notice_for_every_inherited_source():
    assert cpn.check(REPO) == []


def test_a_tree_whose_table_and_release_list_match_it_passes(tmp_path):
    assert cpn.check(_tree(tmp_path, {})) == []


@pytest.mark.parametrize(
    ("files", "named"),
    [
        ({"other/LICENSE": "MIT\n"}, "other/LICENSE"),
        ({"other/UPSTREAM.md": "from elsewhere\n"}, "other/UPSTREAM.md"),
        ({"src/field.rs": "// Adapted from an example of another project\n"}, "src/field.rs:1"),
        ({"src/lib.rs": "// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0 AND Apache-2.0\n"}, "src/lib.rs:1"),
        ({"LICENSES/Other-MIT.txt": "MIT\n"}, "LICENSES/Other-MIT.txt"),
    ],
)
def test_a_new_inherited_source_with_no_row_fails_by_its_path(tmp_path, files, named):
    errors = cpn.check(_tree(tmp_path, files))
    assert len(errors) == 1 and errors[0].startswith(named + ":"), errors


@pytest.mark.parametrize(
    ("row", "said"),
    [
        (ROW.replace("`vendor/LICENSE`", "in the files"), "names no notice file"),
        (ROW.replace("`vendor/LICENSE`", " "), "empty or missing cell"),
        (ROW.replace("`vendor/LICENSE`", "`vendor/NOTICE`"), "vendor/NOTICE, which does not exist"),
        (ROW.replace("`lina-server`", "everywhere"), "ships in 'everywhere'"),
    ],
)
def test_a_row_with_no_notice_or_no_archive_fails(tmp_path, row, said):
    errors = cpn.check(_tree(tmp_path, {cpn.TABLE: HEAD + row + "\n" + OWN}))
    assert any(said in error for error in errors), errors


def test_a_shipped_slices_notice_missing_from_the_release_list_fails(tmp_path):
    errors = cpn.check(_tree(tmp_path, {cpn.RELEASE_LIST: "LICENSE lina-server lina-agent-runtime\n"}))
    assert errors == [f"{cpn.RELEASE_LIST}: the archive lina-server must carry vendor/LICENSE ({cpn.TABLE})"]


def test_without_the_table_the_check_fails(tmp_path):
    _tree(tmp_path, {})
    (tmp_path / cpn.TABLE).unlink()
    assert cpn.check(tmp_path) == [f"{cpn.TABLE} is missing: it holds one row for each inherited source"]


def test_a_license_file_carried_by_release_list_for_package_deps_passes(tmp_path):
    files = {
        "LICENSES/Apache-2.0.txt": "Apache-2.0\n",
        cpn.RELEASE_LIST: RELEASE + "LICENSES/Apache-2.0.txt lina-server\n",
    }
    assert cpn.check(_tree(tmp_path, files)) == []
