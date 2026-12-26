from __future__ import annotations

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

_REPO = Path(__file__).resolve().parents[2]


def ci_format_command(repo: Path) -> str:
    text = (repo / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    matches = re.findall(
        r"-\s*name:\s*Check formatting\s*\n(?:\s*#.*\n|\s*(?:if|env|working-directory):.*\n)*\s*run:\s*(.+)",
        text,
    )
    if len(matches) != 1:
        raise AssertionError(f"expected exactly one 'Check formatting' run command, found {matches!r}")
    return matches[0].strip()


def make_temp_workspace(tmp: Path, repo: Path) -> Path:
    (tmp / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["core"]\nresolver = "3"\n',
        encoding="utf-8",
    )
    core = tmp / "core"
    (core / "src").mkdir(parents=True)
    (core / "tests" / "talk").mkdir(parents=True)
    (core / "Cargo.toml").write_text(
        '[package]\nname = "fake-core"\nversion = "0.1.0"\nedition = "2024"\n\n'
        '[[test]]\nname = "engine_talk"\npath = "tests/engine_talk.rs"\n',
        encoding="utf-8",
    )
    (core / "src" / "lib.rs").write_text("pub fn clean() {}\n", encoding="utf-8")
    (core / "tests" / "engine_talk.rs").write_text(
        'include!(concat!(env!("OUT_DIR"), "/talk_modules.rs"));\n',
        encoding="utf-8",
    )
    (core / "tests" / "talk" / "clean.rs").write_text("pub fn ok() {}\n", encoding="utf-8")
    script = repo / "scripts" / "ci" / "check_rust_fmt.py"
    if script.exists():
        dest = tmp / "scripts" / "ci" / "check_rust_fmt.py"
        dest.parent.mkdir(parents=True)
        shutil.copy2(script, dest)
    return tmp


def run_ci_format(cwd: Path, command: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "-lc", command],
        cwd=cwd,
        check=False,
        capture_output=True,
        text=True,
    )


class CheckRustFmtTest(unittest.TestCase):
    def test_ci_format_command_rejects_unformatted_talk_files(self) -> None:
        command = ci_format_command(_REPO)
        with tempfile.TemporaryDirectory() as raw:
            root = make_temp_workspace(Path(raw), _REPO)

            clean = run_ci_format(root, command)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

            unlisted = root / "core" / "tests" / "talk" / "new_unlisted.rs"
            unlisted.write_text("fn bad(){let x=1;}\n", encoding="utf-8")
            bad_top = run_ci_format(root, command)
            self.assertNotEqual(
                bad_top.returncode,
                0,
                f"CI format command passed on unformatted {unlisted.name}:\n{bad_top.stdout}{bad_top.stderr}",
            )
            self.assertIn("new_unlisted.rs", bad_top.stdout + bad_top.stderr)

            unlisted.unlink()
            nested = root / "core" / "tests" / "talk" / "sub" / "nested_unlisted.rs"
            nested.parent.mkdir(parents=True)
            nested.write_text("fn bad(){let x=1;}\n", encoding="utf-8")
            bad_nested = run_ci_format(root, command)
            self.assertNotEqual(
                bad_nested.returncode,
                0,
                f"CI format command passed on unformatted {nested.name}:\n{bad_nested.stdout}{bad_nested.stderr}",
            )
            self.assertIn("nested_unlisted.rs", bad_nested.stdout + bad_nested.stderr)

            nested.write_text("fn bad() {\n    let x = 1;\n}\n", encoding="utf-8")
            fixed = run_ci_format(root, command)
            self.assertEqual(fixed.returncode, 0, fixed.stdout + fixed.stderr)

    def test_real_checkout_passes_ci_format_command(self) -> None:
        command = ci_format_command(_REPO)
        result = run_ci_format(_REPO, command)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
