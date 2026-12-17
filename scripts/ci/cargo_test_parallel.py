"""Run the Rust tests with several test binaries at a time.

Usage: cargo_test_parallel.py --jobs N <cargo test selection, such as --workspace or --package NAME>
       cargo_test_parallel.py --jobs 1 --engine-only
"""

from __future__ import annotations

import argparse
import hashlib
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
Binary = tuple[str, str, str]
_IGNORED = re.compile(rb"^test result: .*; (\d+) ignored;", re.MULTILINE)

def binaries(messages: Iterable[str]) -> list[Binary]:
    out = []
    for line in messages:
        msg = json.loads(line)
        if msg["reason"] == "compiler-artifact" and msg["executable"] and msg["profile"]["test"]:
            folder = Path(msg["manifest_path"]).parent
            out.append((f"{folder.name} {msg['target']['name']}", msg["executable"], str(folder)))
    return out

def schedule(built: list[Binary]) -> tuple[list[Run], list[Run]]:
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
    if code == 0 and extra[:1] == ["--exact"]:
        # libtest adds the panic annotation to results but omits it from --list.
        passed = {match[1].decode() for match in re.finditer(rb"^test (.+?)(?: - should panic)? \.\.\. ok$", output, re.MULTILINE)}
        expected = set(extra[1:])
        if not expected or passed != expected:
            print(f"::error::Exact test selection mismatch: missing {sorted(expected - passed)}, unexpected {sorted(passed - expected)}")
            return 1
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

def build(selection: list[str]) -> list[Binary]:
    built = subprocess.run(
        ["cargo", "test", "--locked", *selection, "--no-run", "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    )
    return binaries(built.stdout.splitlines())

def listed(binary: Binary) -> set[str]:
    _, executable, folder = binary
    result = subprocess.run([executable, "--list"], cwd=folder, check=True, stdout=subprocess.PIPE, text=True)
    return {line.removesuffix(": test") for line in result.stdout.splitlines() if line.endswith(": test")}

def partition(built: list[Binary], shard: str) -> tuple[list[Run], list[Run], str]:
    """Both runners derive the same split independently of Cargo's artifact order."""
    index = ("first", "second").index(shard)
    if len(built) == 1 and built[0][0] == "lina-core engine_talk":
        names = listed(built[0])
        ordered = sorted(names)
        halves = [ordered[::2], ordered[1::2]]
        if not all(halves) or set(halves[0]) & set(halves[1]) or set().union(*halves) != names:
            sys.exit("::error::Incomplete talk partition")
        return [(*built[0], ["--exact", *halves[index]])], [], json.dumps(halves)

    # Leave docs and Clippy on the shorter workspace half. New targets run there too.
    heavy = {"lina-core node_suite", "lina-core memory_suite", "lina-core lina_core",
             "lina-core goal_suite", "lina-core todo_suite"}
    groups: list[list[Binary]] = [[], []]
    for binary in built:
        groups[int(binary[0] in heavy)].append(binary)
    if not all(groups):
        sys.exit("::error::Empty binary shard")
    plan = json.dumps([sorted(binary[0] for binary in group) for group in groups])
    return *schedule(groups[index]), plan

def engine_targets(core: Path) -> list[str]:
    import tomllib

    manifest = tomllib.loads((core / "Cargo.toml").read_text())
    full = {t["name"] for t in manifest["test"] if "engine" in t.get("required-features", [])}
    tests = core / "tests"
    # A gate can be in tests/name.rs or in a module under tests/name/.
    gated = {
        path.relative_to(tests).parts[0].removesuffix(".rs")
        for path in tests.rglob("*.rs")
        if path != tests / "server/mod.rs"  # Shared fixture switches engines for the same tests.
        and re.search(r'feature\s*=\s*"engine"', path.read_text())
    }
    return sorted(gated - full)

def engine_only() -> list[Run]:
    targets = engine_targets(Path(__file__).resolve().parents[2] / "crates/lina-core")
    if not targets:
        sys.exit("::error::No engine-only targets")
    # List before rebuilding: the feature build can replace the package's executables.
    selection = ["--package", "lina-core", *(arg for target in targets for arg in ("--test", target))]
    default = {binary[0]: listed(binary) for binary in build(selection)}
    engine = {binary[0]: binary for binary in build([*selection, "--features", "engine"])}
    runs: list[Run] = []
    for target in targets:
        label = f"lina-core {target}"
        binary = engine[label]
        names = sorted(listed(binary) - default[label])
        if not names:
            sys.exit(f"::error::{label} has no engine-only tests")
        runs.append((*binary, ["--exact", *names]))
    return runs

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    args, selection = parser.parse_known_args()
    shard = os.environ.get("LINA_CI_SHARD", "all")
    engine_batch = selection == ["--engine-only"]
    if shard != "second" and not engine_batch and "--test" not in selection:
        docs = subprocess.run(["cargo", "test", "--locked", *selection, "--doc"], check=True, stdout=subprocess.PIPE)
        sys.stdout.buffer.write(docs.stdout)
        sys.stdout.buffer.flush()
        if count := ignored(docs.stdout):
            print(f"::error::the doc tests ignored {count} tests: none may be skipped (lina#117)")
            return 1
    plan = ""
    if shard == "all":
        parallel, after = (engine_only(), []) if engine_batch else schedule(build(selection))
    else:
        parallel, after, plan = partition(build(selection), shard)
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        failed = _report(pool.map(_run, parallel))
    failed.extend(_report(map(_run, after)))
    for label in failed:
        print(f"::error::Rust tests failed: {label}")
    if not failed and "LINA_CI_SHARD" in os.environ:
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"plan={shard}-{hashlib.sha256(plan.encode()).hexdigest()}", file=output)
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
