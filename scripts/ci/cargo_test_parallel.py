"""Run the Rust tests with several test binaries at a time.

Usage: cargo_test_parallel.py --jobs N <cargo test selection, such as --workspace or --package NAME>
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from collections.abc import Iterable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# Runs alone after the parallel batch so concurrent binaries do not skew timing (lina#232).
ALONE = (("lina-core forge", "the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree"),)
Run = tuple[str, str, str, list[str]]
_IGNORED = re.compile(rb"^test result: .*; (\d+) ignored;", re.MULTILINE)

def binaries(messages: Iterable[str]) -> list[tuple[str, str, str]]:
    out = []
    for line in messages:
        msg = json.loads(line)
        if msg["reason"] == "compiler-artifact" and msg["executable"] and msg["profile"]["test"]:
            folder = Path(msg["manifest_path"]).parent
            out.append((f"{folder.name} {msg['target']['name']}", msg["executable"], str(folder)))
    return out

def schedule(built: list[tuple[str, str, str]]) -> tuple[list[Run], list[Run]]:
    names_for: dict[str, list[str]] = {}
    for label, name in ALONE:
        names_for.setdefault(label, []).append(name)
    parallel, after = [], []
    for label, executable, folder in built:
        names = names_for.get(label, [])
        parallel.append((label, executable, folder, [arg for name in names for arg in ("--skip", name)]))
        after.extend((label, executable, folder, [name, "--exact"]) for name in names)
    return parallel, after

def _run(binary: Run) -> tuple[str, int, float, bytes]:
    label, executable, folder, extra = binary
    start = time.monotonic()
    # Bytes, never decoded: the macOS job runs with no locale.
    done = subprocess.run([executable, *extra], check=False, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          env={**os.environ, "CARGO_MANIFEST_DIR": folder})
    return label, finished(done.returncode, done.stdout, extra), time.monotonic() - start, done.stdout

def finished(code: int, output: bytes, extra: list[str]) -> int:
    return 1 if code == 0 and ((extra and extra[0] != "--skip" and b"ok. 0 passed" in output) or ignored(output)) else code

def ignored(output: bytes) -> int:
    return sum(int(count) for count in _IGNORED.findall(output))

def _report(results: Iterable[tuple[str, int, float, bytes]]) -> list[str]:
    failed = []
    for label, code, seconds, output in results:
        if code:
            failed.append(label)
            if count := ignored(output):
                print(f"::error::{label} ignored {count} tests: none may be skipped (lina#117)")
        else:
            print(f"::group::{label} ({seconds:.0f}s)", flush=True)
        sys.stdout.buffer.write(output)
        sys.stdout.buffer.flush()
        if not code:
            print("::endgroup::", flush=True)
    return failed

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    args, selection = parser.parse_known_args()
    if "--test" not in selection:
        docs = subprocess.run(["cargo", "test", "--locked", *selection, "--doc"], check=True, stdout=subprocess.PIPE)
        sys.stdout.buffer.write(docs.stdout)
        sys.stdout.buffer.flush()
        if count := ignored(docs.stdout):
            print(f"::error::the doc tests ignored {count} tests: none may be skipped (lina#117)")
            return 1
    built = subprocess.run(
        ["cargo", "test", "--locked", *selection, "--no-run", "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    )
    parallel, after = schedule(binaries(built.stdout.splitlines()))
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        failed = _report(pool.map(_run, parallel))
    failed.extend(_report(map(_run, after)))
    for label in failed:
        print(f"::error::Rust tests failed: {label}")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
