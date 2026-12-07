"""Run the Rust tests with several test binaries at a time.

``cargo test`` runs one test binary after another. The core's test files each start a Postgres of
their own on a free port and spend most of their time waiting on it and on child processes, so
several can run at once on a few cores. This runs the doc tests, builds every test binary once,
then runs the binaries cargo built, ``--jobs`` at a time, each from its package's folder as cargo
does. Cargo names the binaries itself, so none is left out. No cargo command runs while they do:
cargo links ``target/debug/<binary>`` again on every call, and a test that starts that binary at
that moment would find no file.

A test a binary reports as ignored fails that binary: a test that needs something a lane does not
have is left out of that lane's build by a cargo feature, never switched off in place (lina#117).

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


def binaries(messages: Iterable[str]) -> list[tuple[str, str, str]]:
    """``(label, executable, package folder)`` of each test binary in cargo's JSON build messages."""
    out = []
    for line in messages:
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message["executable"] and message["profile"]["test"]:
            folder = Path(message["manifest_path"]).parent
            out.append((f"{folder.name} {message['target']['name']}", message["executable"], str(folder)))
    return out


# Other binaries on the same cores stretch the listing more than the tree it is compared with,
# so this comparison runs alone after the parallel batch (lina#232).
ALONE = (
    (
        "lina-core forge",
        "the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree",
    ),
)


Run = tuple[str, str, str, list[str]]


def schedule(built: list[tuple[str, str, str]]) -> tuple[list[Run], list[Run]]:
    names_for = {}
    for label, name in ALONE:
        names_for.setdefault(label, []).append(name)
    parallel = []
    after = []
    for label, executable, folder in built:
        names = names_for.get(label, [])
        skips = [arg for name in names for arg in ("--skip", name)]
        parallel.append((label, executable, folder, skips))
        after.extend((label, executable, folder, [name, "--exact"]) for name in names)
    return parallel, after


def _run(binary: tuple[str, str, str, list[str]]) -> tuple[str, int, float, bytes]:
    label, executable, folder, extra = binary
    start = time.monotonic()
    # Bytes, never decoded: the macOS job runs with no locale.
    done = subprocess.run([executable, *extra], check=False, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          env={**os.environ, "CARGO_MANIFEST_DIR": folder})
    return label, finished(done.returncode, done.stdout, extra), time.monotonic() - start, done.stdout


def finished(code: int, output: bytes, extra: list[str]) -> int:
    """A listed test that matched nothing still exits 0, and so does a binary with an ignored test."""
    if code == 0 and extra and extra[0] != "--skip" and b"ok. 0 passed" in output:
        return 1
    if code == 0 and ignored(output):
        return 1
    return code


_IGNORED = re.compile(rb"^test result: .*; (\d+) ignored;", re.MULTILINE)


def ignored(output: bytes) -> int:
    """How many tests a binary's result lines count as ignored."""
    return sum(int(count) for count in _IGNORED.findall(output))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    args, selection = parser.parse_known_args()

    # Cargo refuses --doc beside a named target, and a run of named test files has no doc test to run.
    if "--test" not in selection:
        docs = subprocess.run(["cargo", "test", "--locked", *selection, "--doc"], check=True, stdout=subprocess.PIPE)
        sys.stdout.buffer.write(docs.stdout)
        sys.stdout.buffer.flush()
        if count := ignored(docs.stdout):
            print(f"::error::the doc tests ignored {count} tests: none may be skipped (lina#117)")
            return 1
    built = subprocess.run(
        ["cargo", "test", "--locked", *selection, "--no-run", "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8")

    parallel, after = schedule(binaries(built.stdout.splitlines()))
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        failed = _report(pool.map(_run, parallel))
    failed.extend(_report(map(_run, after)))
    for label in failed:
        print(f"::error::Rust tests failed: {label}")
    return 1 if failed else 0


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


if __name__ == "__main__":
    sys.exit(main())
