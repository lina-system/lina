"""Tests for scripts/ci/check_frame_drift.py."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "ci" / "check_frame_drift.py"
RUST_REL = "core/src/adapters/wire/frame.rs"
TS_REL = "agent-runtime/lina/frames.ts"


def _run_cli(repo: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--repo", str(repo)],
        capture_output=True,
        text=True,
        check=False,
    )


def _write_repo(tmp: Path, rust_src: str, ts_src: str) -> Path:
    rust_path = tmp / RUST_REL
    ts_path = tmp / TS_REL
    rust_path.parent.mkdir(parents=True, exist_ok=True)
    ts_path.parent.mkdir(parents=True, exist_ok=True)
    rust_path.write_text(rust_src, encoding="utf-8")
    ts_path.write_text(ts_src, encoding="utf-8")
    return tmp


class CheckFrameDriftTests(unittest.TestCase):
    def test_real_repository_checkout_passes(self) -> None:
        proc = _run_cli(ROOT)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def test_detects_one_sided_ts_and_rust_top_level_fields(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace(
                    "pub request_ids: bool,",
                    "pub request_ids: bool,\n    pub rust_only: bool,",
                    1,
                ),
                ts_src.replace(
                    "request_ids: boolean;",
                    "request_ids: boolean;\n\tts_only?: string;",
                    1,
                ),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('core->engine frame "open": field "rust_only"', proc.stderr)
            self.assertIn('core->engine frame "open": field "ts_only"', proc.stderr)

    def test_detects_one_sided_nested_field(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src,
                ts_src.replace(
                    "export interface BrowserSpec {\n\turl: string;\n\trun: string;\n}",
                    "export interface BrowserSpec {\n\turl: string;\n\trun: string;\n\ttimeout_ms?: number;\n}",
                    1,
                ),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('core->engine frame "open.browser": field "timeout_ms"', proc.stderr)

    def test_detects_one_sided_frame_type_and_engine_to_core_field(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace("    Held,", "    Held,\n    RustPing,", 1),
                ts_src.replace(
                    '| { type: "held" }',
                    '| { type: "held" }\n\t| { type: "ts_pong"; seq: number }',
                    1,
                ).replace(
                    "expires_at?: number;",
                    "expires_at?: number;\n\t\t\t\thit_rate?: number;",
                    1,
                ),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('engine->core: frame "rust_ping"', proc.stderr)
            self.assertIn('engine->core: frame "ts_pong"', proc.stderr)
            self.assertIn('engine->core frame "usage.cache": field "hit_rate"', proc.stderr)

    def test_respects_serde_skip_and_ignores_cfg_test(self) -> None:
        rust_src = """
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToEngine {
    Ping {
        id: String,
        #[serde(skip)]
        local_only: usize,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromEngine {
    Pong { id: String },
}

pub fn decode() {
    const KNOWN: [&str; 1] = ["pong"];
}

#[cfg(test)]
mod tests {
    pub enum ToEngine { Extra { fake: bool } }
}
"""
        ts_src = """
export type CoreFrame = { type: "ping"; id: string };
export type EngineFrame = { type: "pong"; id: string };
"""
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(Path(td), rust_src, ts_src)
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def test_fails_closed_on_missing_or_unparseable_definitions(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(Path(td), "pub struct Nothing {}\n", "export type Nothing = string;\n")
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn("failed to parse frame definitions", proc.stderr)

    def test_detects_frame_name_only_in_from_engine(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace("    Held,", "    Held,\n    RustPing,", 1),
                ts_src.replace(
                    '| { type: "held" }',
                    '| { type: "held" }\n\t| { type: "rust_ping" }',
                    1,
                ),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('engine->core: frame "rust_ping" exists only in FromEngine', proc.stderr)

    def test_detects_frame_name_only_in_known(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace('"noted", "steered",', '"noted", "steered", "ghost",', 1),
                ts_src,
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('engine->core: frame "ghost" exists only in KNOWN', proc.stderr)

    def test_fails_closed_when_known_is_missing(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        ts_src = (ROOT / TS_REL).read_text(encoding="utf-8")
        start = rust_src.find("    const KNOWN:")
        end = rust_src.find("];", start)
        self.assertNotEqual(start, -1)
        self.assertNotEqual(end, -1)
        rust_src = rust_src[:start] + rust_src[end + 2 :]
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(Path(td), rust_src, ts_src)
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn("failed to parse frame definitions", proc.stderr)
            self.assertIn("KNOWN", proc.stderr)


if __name__ == "__main__":
    unittest.main()
