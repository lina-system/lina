"""Run the Rust tests with several test binaries at a time.

``cargo test`` runs one test binary after another. The core's test files each start a Postgres of
their own on a free port and spend most of their time waiting on it and on child processes, so
several can run at once on a few cores. This runs the doc tests, builds every test binary once,
then runs the binaries cargo built, ``--jobs`` at a time, each from its package's folder as cargo
does. Cargo names the binaries itself, so none is left out. No cargo command runs while they do:
cargo links ``target/debug/<binary>`` again on every call, and a test that starts that binary at
that moment would find no file.

Usage: cargo_test_parallel.py --jobs N <cargo test selection, such as --workspace or --package NAME>
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from collections.abc import Iterable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def binaries(messages: Iterable[str]) -> list[tuple[str, str, str]]:
    """``(label, executable, package folder)`` of each test binary in cargo's JSON build messages."""
    out = []
    for line in messages:
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message["executable"] and message["profile"]["test"]:
            folder = Path(message["manifest_path"]).parent
            out.append((f"{folder.name} {message['target']['name']}", message["executable"], str(folder)))
    return out


def _run(binary: tuple[str, str, str]) -> tuple[str, int, float, bytes]:
    label, executable, folder = binary
    start = time.monotonic()
    # Bytes, never decoded: the macOS job runs with no locale.
    done = subprocess.run([executable], check=False, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          env={**os.environ, "CARGO_MANIFEST_DIR": folder})
    return label, done.returncode, time.monotonic() - start, done.stdout


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    args, selection = parser.parse_known_args()

    subprocess.run(["cargo", "test", "--locked", *selection, "--doc"], check=True)
    built = subprocess.run(
        ["cargo", "test", "--locked", *selection, "--no-run", "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8")

    failed = []
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for label, code, seconds, output in pool.map(_run, binaries(built.stdout.splitlines())):
            # A passing binary's output is folded in the log; a failing one stays open.
            if code:
                failed.append(label)
            else:
                print(f"::group::{label} ({seconds:.0f}s)", flush=True)
            sys.stdout.buffer.write(output)
            sys.stdout.buffer.flush()
            if not code:
                print("::endgroup::", flush=True)
    for label in failed:
        print(f"::error::Rust tests failed: {label}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
