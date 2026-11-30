"""A crate added under crates/ joins the Cargo workspace without editing the root manifest (#1035)."""

import json
import shutil
import subprocess
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]


def test_new_crate_under_crates_is_a_workspace_member(tmp_path):
    shutil.copy2(REPO_ROOT / "Cargo.toml", tmp_path / "Cargo.toml")
    shutil.copytree(REPO_ROOT / "crates", tmp_path / "crates")
    probe = tmp_path / "crates" / "workspace-probe"
    (probe / "src").mkdir(parents=True)
    (probe / "Cargo.toml").write_text(
        '[package]\nname = "workspace-probe"\nversion = "0.1.0"\nedition = "2024"\npublish = false\n',
        encoding="utf-8",
    )
    (probe / "src" / "lib.rs").write_text("", encoding="utf-8")

    result = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
    )

    metadata = json.loads(result.stdout)
    members = set(metadata["workspace_members"])
    member_names = {package["name"] for package in metadata["packages"] if package["id"] in members}
    assert "workspace-probe" in member_names
