#!/usr/bin/env python3
"""Check the buildable Rust workspace and retained sources, including core/tests/talk.

    python3 scripts/ci/check_rust_fmt.py [--root <checkout>] [--talk-only]

The old module tree refers to files now in Psyche. Format its files individually,
including the talk tests that core/build.rs used to include (#2808).
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import tomllib
from pathlib import Path


def core_edition(root: Path) -> str:
    manifest = root / "core" / "Cargo.toml"
    if not manifest.is_file():
        raise RuntimeError(f"missing {manifest}")
    data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    edition = data.get("package", {}).get("edition")
    if not isinstance(edition, str) or not edition:
        raise RuntimeError(f"missing [package].edition in {manifest}")
    return edition


def talk_files(root: Path) -> list[Path]:
    talk_dir = root / "core" / "tests" / "talk"
    if not talk_dir.is_dir():
        raise RuntimeError(f"missing {talk_dir}")
    files = sorted(talk_dir.rglob("*.rs"))
    if not files:
        raise RuntimeError(f"no .rs files found under {talk_dir}")
    return [path.relative_to(root) for path in files]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--talk-only",
        action="store_true",
        help="run rustfmt on Talk files without resolving the Cargo workspace",
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository checkout root",
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()

    try:
        edition = core_edition(root)
        files = talk_files(root)
    except RuntimeError as error:
        print(f"check_rust_fmt: {error}", file=sys.stderr)
        return 1

    workspace = root / "crates"
    if not args.talk_only and (workspace / "Cargo.toml").is_file():
        files = sorted(
            path.relative_to(root)
            for folder in ("core", "services/node", "services/telegram")
            for path in (root / folder).rglob("*.rs")
            if "target" not in path.relative_to(root).parts
        )
    else:
        workspace = root
    workspace_ok = args.talk_only or subprocess.run(
        ["cargo", "fmt", "--all", "--check"], cwd=workspace, check=False
    ).returncode == 0
    sources = subprocess.run(
        ["rustfmt", "--check", "--edition", edition, "--config", "skip_children=true", *files],
        cwd=root,
        check=False,
    )
    return 0 if workspace_ok and sources.returncode == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
