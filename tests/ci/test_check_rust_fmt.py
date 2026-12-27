from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_REPO = Path(__file__).resolve().parents[2]


def make_temp_workspace(tmp: Path) -> Path:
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
    return tmp


def run_ci_format(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, _REPO / "scripts/ci/check_rust_fmt.py", "--root", cwd, *args],
        cwd=cwd,
        check=False,
        capture_output=True,
        text=True,
    )


class CheckRustFmtTest(unittest.TestCase):
    def test_replacement_workspace_and_reference_sources_are_both_checked(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = make_temp_workspace(Path(raw))
            workspace = root / "crates"
            (workspace / "src").mkdir(parents=True)
            (workspace / "Cargo.toml").write_text(
                '[workspace]\n[package]\nname="replacement"\nversion="0.1.0"\nedition="2024"\n'
            )
            library = workspace / "src/lib.rs"
            library.write_text("fn bad(){let x=1;}\n")
            self.assertNotEqual(run_ci_format(root).returncode, 0)

            library.write_text("pub fn clean() {}\n")
            (root / "core/src/lib.rs").write_text("mod moved_to_psyche;\n")
            clean = run_ci_format(root)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
            reference = root / "core/src/retained.rs"
            reference.write_text("fn bad(){let x=1;}\n")
            bad = run_ci_format(root)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn(reference.name, bad.stdout + bad.stderr)

    def test_ci_format_command_rejects_unformatted_talk_files(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = make_temp_workspace(Path(raw))

            clean = run_ci_format(root)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

            unlisted = root / "core" / "tests" / "talk" / "new_unlisted.rs"
            unlisted.write_text("fn bad(){let x=1;}\n", encoding="utf-8")
            bad_top = run_ci_format(root)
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
            bad_nested = run_ci_format(root)
            self.assertNotEqual(
                bad_nested.returncode,
                0,
                f"CI format command passed on unformatted {nested.name}:\n{bad_nested.stdout}{bad_nested.stderr}",
            )
            self.assertIn("nested_unlisted.rs", bad_nested.stdout + bad_nested.stderr)

            nested.write_text("fn bad() {\n    let x = 1;\n}\n", encoding="utf-8")
            fixed = run_ci_format(root)
            self.assertEqual(fixed.returncode, 0, fixed.stdout + fixed.stderr)

    def test_talk_only_rejects_unformatted_files_without_a_workspace(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = make_temp_workspace(Path(raw))
            (root / "Cargo.toml").unlink()
            clean = run_ci_format(root, "--talk-only")
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
            unlisted = root / "core/tests/talk/unlisted.rs"
            unlisted.write_text("fn bad(){let x=1;}\n", encoding="utf-8")
            bad = run_ci_format(root, "--talk-only")
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn(unlisted.name, bad.stdout + bad.stderr)

    def test_real_checkout_passes_talk_formatting(self) -> None:
        result = run_ci_format(_REPO, "--talk-only")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
