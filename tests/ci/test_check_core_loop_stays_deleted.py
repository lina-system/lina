"""The engine owns the deleted core modules in both source layouts."""

import shutil
import subprocess
from pathlib import Path

import pytest

SCRIPT = Path("scripts/ci/check_core_loop_stays_deleted.sh")


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    (tmp_path / SCRIPT.parent).mkdir(parents=True)
    shutil.copyfile(Path(__file__).resolve().parents[2] / SCRIPT, tmp_path / SCRIPT)
    src = tmp_path / "core/src"
    (src / "adapters").mkdir(parents=True)
    (src / "lib.rs").write_text("pub mod adapters;\n")
    (src / "adapters.rs").write_text("pub mod serve;\npub(crate) mod tools;\n")
    (src / "adapters/tools.rs").write_text("mod mcp;\n// mod terminal;\n")
    (src / "talk.rs").write_text("mod questions;\nmod steer;\n")
    return tmp_path


def test_other_modules_can_keep_the_same_names(repo: Path):
    result = subprocess.run(["bash", SCRIPT], cwd=repo, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize(("prefix", "parent"), [("", "lib.rs"), ("adapters/", "adapters.rs")])
def test_deleted_files_directories_and_declarations_fail(repo: Path, prefix: str, parent: str):
    src = repo / "core/src"
    base = src / prefix
    (base / "serve").mkdir()
    (base / "serve/questions.rs").touch()
    (base / "tools/terminal").mkdir(parents=True)
    (base / "tools.rs").write_text("#[cfg(test)] mod read_file;\n")
    (base / "serve.rs").write_text("mod questions;\n")
    (src / parent).write_text("pub(crate) mod mcp;\n")

    result = subprocess.run(["bash", SCRIPT], cwd=repo, capture_output=True, text=True)
    assert result.returncode == 1
    assert f"core/src/{prefix}serve/questions is back" in result.stderr
    assert f"core/src/{prefix}tools/terminal is back" in result.stderr
    assert f"core/src/{prefix}tools.rs declares mod read_file" in result.stderr
    assert f"core/src/{prefix}serve.rs declares mod questions" in result.stderr
    assert f"core/src/{parent} declares mod mcp" in result.stderr
