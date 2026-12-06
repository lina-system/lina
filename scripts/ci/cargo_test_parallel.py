"""Run ``cargo test`` with several test binaries at a time.

``cargo test`` runs one test binary after another. The core's test files each start a Postgres of
their own on a free port and spend most of their time waiting on it and on child processes, so
several can run at once on a few cores. This builds everything once, then runs one ``cargo test``
per target (a package's unit tests, each file under ``tests/``, its doc tests), ``--jobs`` at a
time. The targets come from ``cargo metadata``, so none is left out, and each still runs under
cargo with the environment a test expects.

Usage: cargo_test_parallel.py --jobs N (--workspace | --package NAME ...)
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor


def units(metadata: dict, packages: list[str] | None) -> list[list[str]]:
    """One ``cargo test`` selection per test target of ``packages`` (every package when ``None``)."""
    out: list[list[str]] = []
    for package in metadata["packages"]:
        name = package["name"]
        if packages is not None and name not in packages:
            continue
        tested = [target for target in package["targets"] if target["test"]]
        kinds = {kind for target in tested for kind in target["kind"]}
        unit = [flag for kind, flag in (("lib", "--lib"), ("bin", "--bins")) if kind in kinds]
        if unit:
            out.append(["--package", name, *unit])
        out += [["--package", name, "--test", target["name"]] for target in tested if "test" in target["kind"]]
        if any(target["doctest"] for target in package["targets"]):
            out.append(["--package", name, "--doc"])
    return out


def _run(unit: list[str]) -> tuple[list[str], int, float, bytes]:
    start = time.monotonic()
    # Bytes, never decoded: the macOS job runs with no locale.
    done = subprocess.run(["cargo", "test", "--locked", *unit], check=False,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return unit, done.returncode, time.monotonic() - start, done.stdout


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument("--workspace", action="store_true")
    scope.add_argument("--package", action="append")
    args = parser.parse_args()

    selection = ["--workspace"] if args.workspace else [arg for name in args.package for arg in ("--package", name)]
    subprocess.run(["cargo", "test", "--locked", *selection, "--no-run"], check=True)
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        check=True, capture_output=True).stdout)

    failed = []
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for unit, code, seconds, output in pool.map(_run, units(metadata, args.package)):
            label = " ".join(unit)
            # A passing target's output is folded in the log; a failing one stays open.
            if code:
                failed.append(label)
            else:
                print(f"::group::{label} ({seconds:.0f}s)", flush=True)
            sys.stdout.buffer.write(output)
            sys.stdout.buffer.flush()
            if not code:
                print("::endgroup::", flush=True)
    for label in failed:
        print(f"::error::cargo test {label} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
