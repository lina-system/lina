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
MODULE_CARRIED = f"{cpn.MODULE_TEXT} lina-server\n{cpn.MODULE_LIST} lina-server\n"
RELEASE = "LICENSE lina-server lina-agent-runtime\nvendor/LICENSE lina-server\n" + MODULE_CARRIED
TERMS = (REPO / cpn.MODULE_TEXT).read_bytes()
MODULE_LINE = f"// SPDX-License-Identifier: {cpn.MODULE}\n"
MODULE_LIST = "".join(f"planned {f}\n" for f in cpn.MODULE_FOLDERS) + "# list\nfolder engine/\ncovered engine/recall.rs\nexcluded engine/README.md: documentation\n"


def _tree(root: Path, files: dict[str, str | bytes]) -> Path:
    base = {
        "LICENSE": "own\n",
        "vendor/LICENSE": "MIT\n",
        "vendor/code.rs": "// Vendored from example.org\n",
        "src/own.rs": "// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0\n",
        "engine/recall.rs": MODULE_LINE + "fn recall() {}\n",
        "engine/README.md": "How it works.\n",
        cpn.MODULE_TEXT: TERMS,
        cpn.MODULE_LIST: MODULE_LIST,
        cpn.TABLE: HEAD + ROW + "\n" + OWN,
        cpn.RELEASE_LIST: RELEASE,
    }
    for name, text in {**base, **files}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text if isinstance(text, bytes) else text.encode())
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
    errors = cpn.check(_tree(tmp_path, {cpn.RELEASE_LIST: "LICENSE lina-server lina-agent-runtime\n" + MODULE_CARRIED}))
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


@pytest.mark.parametrize(
    ("files", "named"),
    [
        ({"engine/new.rs": "fn new() {}\n"}, "engine/new.rs: new in a folder"),
        ({"engine/prompts/new.md": "Judge this.\n"}, "engine/prompts/new.md: new in a folder"),
        ({"core/src/application/inner_new.rs": "fn new() {}\n"}, "core/src/application/inner_new.rs: new in core/src/application/"),
        ({"core/src/application/refiner/new.rs": "fn new() {}\n"}, "core/src/application/refiner/new.rs: new in core/src/application/"),
        ({"engine/recall.rs": "fn recall() {}\n"}, "engine/recall.rs: "),
        ({"engine/view.sql": "SELECT 1;\n", cpn.MODULE_LIST: MODULE_LIST + "covered engine/view.sql\n"}, "engine/view.sql: "),
        ({cpn.MODULE_LIST: MODULE_LIST + "folder engin/\n"}, f"{cpn.MODULE_LIST}: the folder engin/ holds no file"),
        ({cpn.MODULE_LIST: MODULE_LIST + "planned next/\n", "next/new.rs": "fn new() {}\n"}, "next/new.rs: new in a folder"),
        ({"engine/recall.rs": MODULE_LINE + "// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0\n"}, "engine/recall.rs: "),
        ({"engine/recall.rs": MODULE_LINE + "// Ported from another project\n"}, "engine/recall.rs:2: "),
        ({"engine/README.md": MODULE_LINE}, "engine/README.md: carries"),
        ({"engine/recall.rs": MODULE_LINE + "// Copied from https://example.org/x\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Copyright (c) 2020 Someone\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Copyright 2020 Someone\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Copyright (c) Someone\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Copyright 2020 Someone, changed by LINA\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Licensed under the MIT License, changed for LINA\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// Derived from someone/project (MIT)\n"}, "engine/recall.rs:2: "),
        ({"engine/recall.rs": MODULE_LINE + "// spdx-licence-identifier: MIT\n"}, "engine/recall.rs: "),
        ({"engine/x.toml": "a = 1\n", cpn.MODULE_LIST: MODULE_LIST + "covered engine/x.toml\n"}, "engine/x.toml: "),
        ({cpn.MODULE_LIST: MODULE_LIST.replace("planned world-engine/", "planned world-engin/")}, f"{cpn.MODULE_LIST}: does not name the folder world-engine/"),
        ({"src/copy.rs": MODULE_LINE}, "src/copy.rs: carries"),
        ({"vendor/copy.rs": MODULE_LINE}, "vendor/copy.rs: carries"),
        ({cpn.MODULE_LIST: MODULE_LIST + "covered engine/gone.rs\n"}, f"{cpn.MODULE_LIST}: engine/gone.rs is not a file"),
        ({cpn.MODULE_LIST: MODULE_LIST + "covered engine/recall.rs\n"}, f"{cpn.MODULE_LIST}: engine/recall.rs has two entries"),
        ({cpn.MODULE_LIST: MODULE_LIST + "excluded src/own.rs: elsewhere\n"}, f"{cpn.MODULE_LIST}: src/own.rs is excluded"),
        ({cpn.MODULE_LIST: MODULE_LIST + "covered vendor/code.rs\n", "vendor/code.rs": MODULE_LINE},
         f"{cpn.MODULE_LIST}: vendor/code.rs lies in a row"),
        ({cpn.RELEASE_LIST: RELEASE.replace(f"{cpn.MODULE_TEXT} lina-server", f"{cpn.MODULE_TEXT} lina-agent-runtime")},
         f"{cpn.RELEASE_LIST}: the archive lina-server must carry {cpn.MODULE_TEXT}"),
        ({cpn.RELEASE_LIST: RELEASE.replace(f"{cpn.MODULE_LIST} lina-server", f"{cpn.MODULE_LIST} lina-agent-runtime")},
         f"{cpn.RELEASE_LIST}: the archive lina-server must carry {cpn.MODULE_LIST}"),
    ],
)
def test_the_module_license_and_its_list_agree_with_the_tree(tmp_path, files, named):
    errors = cpn.check(_tree(tmp_path, files))
    assert len(errors) == 1 and errors[0].startswith(named), errors


@pytest.mark.parametrize("text", [TERMS.replace(b"written", b"spoken", 1), TERMS + b"\n", TERMS.replace(b"\n", b"\r\n"), b""],
                         ids=["a changed word", "an added line", "other line ends", "no text"])
def test_terms_that_are_not_the_approved_text_fail(tmp_path, text):
    assert text != TERMS
    errors = cpn.check(_tree(tmp_path, {cpn.MODULE_TEXT: text}))
    assert len(errors) == 1 and errors[0].startswith(f"{cpn.MODULE_TEXT}: differs from the text the owner approved"), errors


def test_a_planned_folder_and_a_covered_prompt_pass(tmp_path):
    files = {"engine/judge.md": "Judge this.\n", cpn.MODULE_LIST: MODULE_LIST + "planned next/\ncovered engine/judge.md\n"}
    assert cpn.check(_tree(tmp_path, files)) == []


def test_only_absent_planned_folders_need_no_covered_files(tmp_path):
    planned = "".join(f"planned {folder}\n" for folder in cpn.MODULE_FOLDERS)
    root = _tree(tmp_path, {cpn.MODULE_LIST: planned, "engine/recall.rs": "fn recall() {}\n"})
    assert cpn.check(root) == []

    (root / cpn.MODULE_LIST).write_text(
        planned + "folder engine/\nexcluded engine/recall.rs: utility\nexcluded engine/README.md: docs\n"
    )
    assert cpn.check(root) == [f"{cpn.MODULE_LIST}: names no covered file"]


def test_reappearing_module_needs_a_coverage_entry(tmp_path):
    planned = "".join(f"planned {folder}\n" for folder in cpn.MODULE_FOLDERS)
    root = _tree(tmp_path, {
        cpn.MODULE_LIST: planned,
        "engine/recall.rs": "fn recall() {}\n",
        "core/src/world/new.rs": "fn new() {}\n",
    })
    errors = cpn.check(root)
    assert f"{cpn.MODULE_LIST}: names no covered file" in errors
    assert any(error.startswith("core/src/world/new.rs: new in a folder") for error in errors)


@pytest.mark.parametrize("part", ["inner_new.rs", "services.rs", "services/mcp.rs"])
def test_planned_folders_still_require_review_of_new_application_parts(tmp_path, part):
    planned = "".join(f"planned {folder}\n" for folder in cpn.MODULE_FOLDERS)
    new = f"core/src/application/{part}"
    root = _tree(tmp_path, {
        cpn.MODULE_LIST: planned,
        "engine/recall.rs": "fn recall() {}\n",
        "core/src/application/intake/new.rs": "fn take() {}\n",
        new: "fn new() {}\n",
    })
    errors = cpn.check(root)
    assert len(errors) == 1 and errors[0].startswith(f"{new}: new in core/src/application/"), errors

    (root / cpn.MODULE_LIST).write_text(planned + f"covered {new}\n")
    (root / new).write_text(MODULE_LINE + "fn new() {}\n")
    assert cpn.check(root) == []


def test_a_mixed_folder_takes_covered_files_and_its_other_parts(tmp_path):
    files = {"core/src/application/inner_new.rs": MODULE_LINE, "core/src/application/intake.rs": "fn take() {}\n",
             "core/src/application/intake/new.rs": "fn new() {}\n",
             cpn.MODULE_LIST: MODULE_LIST + "covered core/src/application/inner_new.rs\n"}
    assert cpn.check(_tree(tmp_path, files)) == []


def test_linas_own_wording_in_a_covered_file_passes(tmp_path):
    own = ["The key is derived from sleep/activity signals.", "Copied from bonds/context so both agree.",
           "Licensed under the LINA Module License 1.1.", "Copyright (c) 2026 LINA"]
    files = {"engine/recall.rs": MODULE_LINE + "".join(f"// {line}\n" for line in own)}
    assert cpn.check(_tree(tmp_path, files)) == []


def test_a_covered_file_that_is_no_text_fails(tmp_path):
    root = _tree(tmp_path, {})
    (root / "engine/recall.rs").write_bytes(MODULE_LINE.encode() + b"// Ported from \xff\n")
    errors = cpn.check(root)
    assert len(errors) == 1 and errors[0].startswith("engine/recall.rs: "), errors


def test_an_exclusion_needs_a_reason(tmp_path):
    errors = cpn.check(_tree(tmp_path, {cpn.MODULE_LIST: MODULE_LIST.replace(": documentation", "")}))
    assert errors[0].startswith(f"{cpn.MODULE_LIST}: 'excluded engine/README.md' is not"), errors
